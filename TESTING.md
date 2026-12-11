# Vantheor OS 测试记录

## 2026-12-10 后续迭代：锁屏验证码重试路径

| 验收 | 实测结果 |
| --- | --- |
| 症状 | 用户输完密码后拿到的 6 位码 30 秒即过期，输错后停在码阶段：不重印新码、不能回退，只能重启 |
| 修复 | 码被拒时打印 `VANTHEOR login: code-retry user=admin step=… code=NNNNNN`；Esc 回到密码阶段；码阶段空闲超过 `login timeout` 自动退回密码阶段并重绘 |
| 测试 | `boot-login` 第二段在 `challenge` 后故意输 `000000`，断言 `code-retry` 出现并从中取新码解锁 |
| 结果 | `PASS boot-login … lockout=3 mfa=1 code-retry=1 idle-lock=1` |
| 边界 | 码窗口仍为单步 30 秒（接受当前步与下一步）；未实现「记住设备」或延长挑战 |

## 2026-12-10 后续迭代：窗口内容裁剪 / 光标保存-恢复 / 指针提速 / 浏览器上 Dock

| 验收 | 实测结果 |
| --- | --- |
| 症状 | 用户反馈仍闪、鼠标慢、找不到原生应用与浏览器；截图显示终端内容溢出边框、左上角残留红绿灯方块（旧帧幽灵） |
| 根因 A | 七种应用的内容按固定行数铺画，**不裁剪到窗口体**，窗口缩小后文字/底色溢出边框；溢出像素不属于任何窗口矩形，拖动时脏区覆盖不到，永久残留 |
| 修复 A | `draw_window` 派生 `body_canvas`（窗口体 ∩ 整帧脏区），所有内容改画其上 |
| 根因 B | 指针移动 = 两次整场景裁剪遍历（每次 3.26M 周期 ≈ 1 ms） |
| 修复 B | 保存-恢复式光标：`BACKING` 存 8×13 扫描像素，移动时恢复旧像素 → 抓取新像素 → 画箭头，不再遍历场景 |
| 度量 | QEMU：`VANTHEOR gfx: cursor moved=1 cycles=363953 pixels=104 full_frame_cycles=3262856 ok=1` → 单次移动 ≈ 局部重绘的 1/9；VMware SVGA 同一行 `cycles=10001`（≈3 µs） |
| 修复 C | PS/2 采样 100→200 Hz（只改 `0xF3` 的参数值）。**未加**增益/分辨率命令：多加命令对会让 8042 失步，A/B 实测 `boot-browser` 的 SYN 握手变成 `connect reason=read-timeout`（恢复原初始化序列后同一场景立即 PASS） |
| 修复 D | Dock 6→7 格，新增 `B`（浏览器，点开 `about:home`）；六格宽度不变（344 px），七格 392 px |
| 回归 | `boot-release` PASS（`gfx: repaint` 校验和仍相等）；`boot-pointer-frames` PASS `moves=20 frames=3`；全量 44 场景 PASS |
| 边界 | 仍无双缓冲/垂直同步，大范围重绘仍可能有一道撕裂线；光标保存-恢复要求所有重绘走 `gfx::paint`/`repaint` |

## 2026-12-10 后续迭代：窗口边缘吸附

| 验收 | 实测结果 |
| --- | --- |
| 能力 | 拖标题栏到左/右边缘松手 → 占工作区左/右半；拖到顶部 → 铺满工作区；判定带 `SNAP_MARGIN=8` px |
| 实现 | `wm::drag_to` 记录边缘区（离开即取消），`wm::end_drag` 应用并打印 `VANTHEOR wm: snap window=… kind=… x=… y=… width=… height=…`；吸附前保存浮动矩形并标记最大化，绿灯一次即复原 |
| 证据 | `VANTHEOR wm: snap window=1 kind=left x=8 y=40 width=952 height=1080`（1920×1200，工作区 1904×1080） |
| 断言 | marker `VANTHEOR wm: snap ` + `kind=left` + `width == (screen_width-2x)/2 ±2` + `32 <= y` 且 `y+height <= screen_height`（`boot-release`） |
| 未回归 | 手势跑在测量读数之后并立刻 `toggle_maximize` 复原：`apps: window drag moves=3 delta=24,18`、`apps: session windows=6 commands=13`、`wm: controls maximize=1 … restore=2` 全部不变 |
| 边界 | 仅左/右/上三个方向；无四角四分之一瓷砖、无吸附预览、无多显示器边缘；松手才应用 |

## 2026-12-10 后续迭代：闪烁收尾（指针移动与锁屏的脏矩形重绘）

| 验收 | 实测结果 |
| --- | --- |
| 症状 | 用户反馈仍「一闪一闪」，锁屏时只看到几段横向蓝色渐变带（壁纸已画、内容未画的中间帧） |
| 根因一 | `apps.rs` 锁屏分支对每个事件（含鼠标移动）都 `gfx::render()`；锁屏不画指针，等于按鼠标报告频率整屏合成 |
| 根因二 | 桌面只要本批有输入就整屏重绘，而指针与拖动全靠鼠标报告驱动 |
| 修复 | `pump` 返回 `Batch{events,scene,pointer}`，`handle_event` 返回 `Change::{None,Pointer,Scene}`；`session.rs` 仅在 `scene` 时整屏渲染，指针批走 `gfx::repaint(脏区)` + `gfx::repaint_pointer()`；锁屏只对按键重绘 |
| 脏区来源 | `wm::add_damage`/`damage_window`/`take_damage`；`drag_to`/`resize_to` 记录「旧矩形 ∪ 新矩形」并外扩 16 px（阴影 + 焦点光晕） |
| 指针矩形 | `static POINTER_AT` 记住精灵上次位置，先重绘旧 8×13 矩形再重绘新矩形；`paint()` 锁屏早退时清成 `None` |
| A/B 证据 | 新用例 `boot-pointer-frames`：键入 `free` → 20 次 `mouse_move 6 4` → 键入 `ls`，`frames=` 差值**旧 23 / 新 3**；`ValueError: 20 motion reports cost 23 full frames` 是旧路径的对照记录 |
| 回归 | 全量 44 场景全 PASS；`boot-login lockout=3 mfa=1 idle-lock=1`；启动自检 `gfx: repaint` 的局部/整屏校验和仍相等 |
| 边界 | 无双缓冲、无垂直同步、无逐像素脏矩形合并；拖动按整窗矩形的并集重绘；场景变化（开合窗口、切换主题、初次进桌面）仍整屏合成 |

## 2026-12-10 后续迭代：桌面重绘与输入队列（「疯狂跳动」）

| 验收 | 实测结果 |
| --- | --- |
| 症状 | 桌面持续抖动/撕裂，帧计数高速增长（55351），输入 `dropped_events=97 events=55` |
| 根因 | `session.rs` 用累计事件数判断「本帧有输入」，首次输入后每轮循环都整屏重绘；空闲时 100 Hz tick 唤醒 `hlt`，等于每秒一百次全屏写帧缓冲 |
| 修复 | 按**本批** `handled` 决定是否重绘；`input.rs` 按钮事件优先入队，队列满时淘汰最旧的指针移动（`Queue::push_keep_state`） |
| 空闲帧数 | `idle-frames`：键入 `ls` → 空转 4 s → 再键入 `ls`，`frames=` 3 → 6，增量 3 = 第二次的 2 字母 + 回车，**空转 0 帧**（修复前约 400 帧/4 s） |
| 边界 | 一批输入一次整屏重绘；`gfx::repaint(area)` 局部重绘仅用于启动自检；无双缓冲/垂直同步，高频拖动指针有可见延迟 |

## 2026-12-10 后续迭代：主动 TCP 重传修正

| 验收 | 实测结果 |
| --- | --- |
| 症状 | `boot-browser` 取页 `stage=connect reason=read-timeout`，宿主服务器 `accept` 超时记录 `b'error timed out'`（连接建立但无数据） |
| 先排除本轮改动 | 用上一轮镜像（`msi-v5` 的 `vantheor-flat.vmdk`）跑同一测试，**同样失败**，故与线程改动无关 |
| 根因 | `stream_connect_to` 每次重试都推进序号再发 SYN，三次 SYN 三个序号；对端为第一次 SYN 建的连接被 `accept` 取走，数据却走在后来的连接上 |
| 修正 | SYN 重传复用第一次的序号（`syn` 提到循环外，握手成功后 `snd_nxt = syn + 1`），迟到 SYN-ACK 也能被后续尝试认领 |
| 验证 | `PASS boot-browser … pages=6 nodes=39 lines=101 links=3 missing=0 images=2 colours=8 rules=4 page_lit=11310 heading_px=1152 image_px=4608 style_px=2008 rule_px=1470 layout_px=4411 net_px=4028 net_rule_px=1960 net_body=296 refusal=connect-timeout`，连续两次通过（`refusal` 是连 `10.0.2.2:1` 的负例，仍按预期超时） |

## 2026-12-10 后续迭代：Linux `clone` 用户线程与阻塞 `futex`

通用启动场景 `boot-release` 覆盖（`BOOT_MESSAGES` 增 `VANTHEOR linux: threads clones=`，`host_tests` 增 `-p vantheor-uthread`）。

| 验收 | 实测结果 |
| --- | --- |
| 线程表（宿主机） | `crates/uthread` 10 项 `test result: ok`：`reset_installs_one_runnable_thread`、`spawn_hands_out_distinct_tids_and_frames`、`an_exhausted_table_refuses_a_spawn`、`a_parked_thread_leaves_the_round_robin_until_a_wake`、`a_wake_moves_only_the_threads_waiting_on_its_address`、`a_wake_respects_the_requested_count`、`exit_answers_the_next_runnable_thread_and_the_last_one_ends_it`、`exit_skips_a_parked_thread_and_finishes_when_none_can_run`、`the_registered_tid_word_is_cleared_once`、`exit_group_retires_every_live_thread` |
| 真的创建了 4 个线程 | `VANTHEOR linux: threads clones=4 exits=5 switches=10 tid_words=5 futex_waits=5 futex_wakes=5 futex_deadlocks=0 live=0 waiting=0 limit=16` |
| 用户态自证 | `VANTHEOR linux: threads counter=4000 workers=4 futex=ok tls=ok tid=ok`：4000 次原子自增（4×1000）、4 个 worker 从 gate 返回、`%fs` 每线程独立、`gettid`/`set_tid_address` 与线程一致 |
| `futex` 真阻塞与唤醒 | 同一行 `futex_waits=5`（4 个 worker 在 gate 上 + 主线程在 finished 上）、`futex_wakes=5`（主线程一次唤醒 4 个 + worker 唤醒主线程）；`futex_deadlocks=0` |
| 退出无线程泄漏 | `exits=5`（4 worker + 主线程）、`tid_words=5`（每个注册的 tid 字在退出时被内核清零，程序自己也核对四个字为 0）、`live=0`、`waiting=0` |
| 切换正确性回归 | 第一版只保存 `rax`/参数/`rip`/`rflags`/`rsp`，被唤醒的主线程带着 worker 的 `r14` 继续跑，在 `while READY != 4` 处 `cr2=0x0` 缺页；把 `rbx`/`rbp`/`r12`–`r15` 并入 `SyscallFrame` 与 `Context` 后同一场景转为 PASS |
| 无死锁退化 | 无其它可运行线程的 `FUTEX_WAIT` 返回 `EDEADLK` 并打印 `VANTHEOR linux: futex wait refused address=… runnable=0`，本场景 `futex_deadlocks=0` 说明正常路径没有走到这条边界 |
| 旧证据未回归 | 同一次启动 `VANTHEOR linux: compat verified syscalls=110 exit=0 mmap=0x8000040000 brk=0x800010a000 tid_cleared=1 random=16`、`dyn modules=2 relocations=11 … value=0x1122334455667788 syscalls=2 exit=0` |
| 全量回归 | `run_tests` **35/35 PASS**（含 `boot-browser`、`boot-socket`、`boot-net` 等网络场景），`host_tests` 全 OK（含 `vantheor-uthread` 10 项） |
| VMware 复验 | 重建后的 `VANTHEOR OS 2026-12-10 clone-v6` 串口日志含上述两行 `threads …` 与 `VANTHEOR session: ready`，且 `dyn modules=2 …` 未被破坏 |
| 边界 | 线程不并行（单核协作，只在 `syscall` 边界切换）；无 fork 语义（`clone` 无 `CLONE_VM` → `EINVAL`）、无 `CLONE_VFORK`/`CLONE_NEW*`；`FUTEX_WAIT_BITSET`/`REQUEUE`/超时/`CLOCK_REALTIME` → `ENOSYS`；无优先级与亲和；信号仍全进程共享投给运行中的线程；描述符表全进程共用；无 pthread 运行时与线程局部析构 |

## 2026-12-10 后续迭代：PCI MSI 路由（VMware EFI 的 SATA 完成中断）

QEMU 场景 `boot-ahci-irq` 继续验证 INTx 路径；消息路径由 VMware Workstation 的 EFI 虚拟机验证（该固件把中断线留成 `0xff`，正是需要 MSI 的情形）。

| 验收 | 实测结果 |
| --- | --- |
| 能力结构解析 | `crates/hw-abi` 新增 5 项（`decodes_a_wide_masked_capability`、`decodes_a_narrow_capability`、`rejects_a_foreign_or_truncated_structure`、`composes_a_message_for_a_destination_and_vector`、`enabling_control_keeps_capabilities_and_clears_the_message_count`），该 crate 共 14 项 `test result: ok` |
| 诊断证据（修复前） | VMware 串口 `ahci diag command=0x0006 status=0x0030 caps=4`、`cfg0x3c=0x000001ff`（`line=0xff`、`pin=1`）、`ghc=0x80000002 is=0x00000001 pxis=0x00000001`：HBA 已在断言，但 `irq test ... irqs=0 is=0x0 pxis=0x0 status=absent`，说明 GSI 16 不是控制器真正连的线 |
| 消息路由 | `VANTHEOR hw: ahci irq mode=msi line=255 pin=1 vector=47 address=0x00fee00000 data=0x002f ports=30 status=ready`（`0xfee00000` 是本机 LAPIC 目的地址窗口，`0x2f` 即向量 47） |
| 中断真的送达 | `VANTHEOR hw: ahci irq test vector=47 mode=msi address=0x00fee00000 data=0x002f port=0 irqs=1 pxie=0x400041 is=0x1 pxis=0x1 events=0 status=ok`：`irqs=1` 是处理程序进入次数，`is`/`pxis` 是它读到的 DHRS 因 |
| INTx 未回归 | QEMU `PASS boot-ahci-irq line=10 gsi=10 port=2 irqs=1 pxie=0x400041 pxis=0x1`；`line=10` 走的是 MADT 的 ISA 覆盖分支，与 MSI 分流互不影响 |
| 边界 | 无 MSI-X、无 MME 多向量、能力链仍用 CF8/CFC（无 ECAM）；只有 AHCI 走消息中断（e1000/NVMe/xHCI 未接）；per-vector 掩码寄存器只清零未回读；只有 VMware EFI 与 QEMU 两个虚拟平台的证据 |

## 2026-12-10 后续迭代：virgl SUBMIT_3D

| 验收 | 实测结果 |
| --- | --- |
| 3D 上下文与资源 | `boot-gpu-gl`：`virgl offered=1 capset=1 version=1 max_size=308`、`context ctx=1 created=1`、`resource id=2 ... accepted=1` |
| SUBMIT_3D 提交 | 串口 `VANTHEOR gpu: virgl submit3d bytes=4 accepted=0 response=0x1205 reason=state-objects`；QEMU 日志 `virtio_gpu_virgl_process_cmd: ctrl 0x207, error 0x1205` |
| 解释 | `0x1205` 是 `VIRTIO_GPU_RESP_ERR_INVALID_PARAMETER`：最小 NOP 流被 virglrenderer 拒绝，因为它需要 Mesa 级状态对象；测试只断言「已提交且如实记录拒绝」，不声明渲染 |
| 边界 | 无 rasterizer/framebuffer/shader 状态对象，无 `accepted=1` 的 3D 命令，无渲染输出 |

## 2026-12-10 后续迭代：发行吊销表与离线签名

| 验收 | 实测结果 |
| --- | --- |
| 吊销表验签与匹配 | `boot-release` 串口 `VANTHEOR release: revocation entries=0 verify=ok self_test=rejected`；生产表由根密钥签发且为空，自检表写入本次签名者 key id，`self_test=rejected` 证明验签、解析与匹配都真的执行了 |
| 篡改拒绝 | 修改任一份吊销表的签名字节会让 `revocation_state` 返回 `None`，`verify` 以 `release: revocation list signature invalid` 失败（不静默放行） |
| 离线签名 | `python tools/keys/offline_sign.py sign build/offline_manifest.txt --seed tools/keys/dev_ed25519.seed --out build/offline_manifest.sig` → `signed ... bytes=29 sha256=9de8f511c622614a public=a5812e7f1b837811`；`verify` → `status=ok`；把清单 `nvme=1` 改成 `nvme=2` 后验签以 `cryptography.exceptions.InvalidSignature` 退出 1 |
| 边界 | 无 TPM（本机无 `swtpm`）、无 LMS 离线签名脚本、Secure Boot 未启用、无恢复分区/网络更新、审计密钥仍内嵌 |

## 2026-12-10 后续迭代：Win32 窗口类、消息循环与 ring 3 窗口过程调用

通用启动场景 `boot-release` 覆盖，`check_serial` 顺序断言（含 `window class=` 与 `messages windows=` 两条新标记）+ `windows_messages`/`windows_gdi`/`windows_services` 正则。

| 验收 | 实测结果 |
| --- | --- |
| 导入与网关 | `VANTHEOR windows: PE loaded base=0x8000000000 entry=0x8000001070 sections=4 pages=5 imports=23`，`compat verified imports=23 calls=69 exit=0` |
| 窗口类 | `RegisterClassExA` 提交 `lpfnWndProc=0x80000010a0`（落在镜像可执行节内）与 `lpszClassName="VantheorCompat"`，串口 `window class=VantheorCompat proc=0x80000010a0 status=registered`；未注册类名的 `CreateWindowExA` 返回 0 |
| 窗口对象 | 两个窗口各自有独立客户区：`window handle=0x4000 class=VantheorCompat title=Win32 GDI at=10,10 size=200x100 status=created`、`window handle=0x4001 … title=Win32 Panel at=40,40 size=160x90 status=created`；超过 256×144 的请求被拒绝而不是静默裁剪 |
| 消息队列 | 创建排队 `WM_CREATE`、`ShowWindow` 排队 `WM_SHOWWINDOW`/`WM_SIZE`/`WM_PAINT`、程序 `PostMessageA` 两条 `WM_APP`、销毁排队 `WM_DESTROY`；`messages windows=2 posted=12 dispatched=12 paints=2 defproc=4 status=ok`（`dispatched` 是内核真正 `iretq` 进窗口过程的次数） |
| 窗口过程真的被调用 | 冒烟程序里没有任何一处直接调用 `wnd_proc`：`WM_CREATE`（计数 2）、`WM_PAINT`（`BeginPaint`/`TextOutA`/`EndPaint`）、`WM_APP`（计数 2）、`WM_DESTROY`（计数 2）全部由 `GetMessageA` + `DispatchMessageA` 送达；`DispatchMessageA` 返回窗口过程放回的 `LRESULT`，过程 `ret` 经注入的 `int 0x3f` 返回桩恢复到被挂起的调用，程序随后以状态 0 退出 |
| 默认过程 | `WM_SHOWWINDOW` 与 `WM_SIZE` 落到 `DefWindowProcA`，共 4 次，与 `defproc=4` 一致；`WM_CLOSE` 在 shim 内转 `DestroyWindow` |
| GDI（每窗口） | `gdi window=0x4000 surface=200x100 pixels=201 checksum=0x7388017329deeaf8 status=painted`、`gdi window=0x4001 surface=160x90 pixels=201 checksum=0x70202f8318fe4598 status=painted`；宿主断言窗口数 ≥2、每个客户区非空、像素总数 ≥10 |
| 边界 | `GetMessageA` 不阻塞（无输入源接到窗口，队列空即返回 0，按 `WM_QUIT` 语义结束循环）；`TranslateMessage` 恒返回 0；无 `SendMessageA`、菜单/控件/对话框与 `PostThreadMessageA`；Win32 窗口不进 `wm` 桌面合成器；无 NT 对象/同步、SEH、DLL 重定位、Direct3D 与音频 |

## 2026-12-10 后续迭代：Win32 shim（DLL、注册表、窗口/GDI，v2 历史记录）

通用启动场景 `boot-release` 覆盖，`check_serial` 顺序断言 + `windows_services`/`windows_gdi`/`windows_library`/`windows_registry` 正则。

| 验收 | 实测结果 |
| --- | --- |
| 导入与网关 | `VANTHEOR windows: PE loaded base=0x8000000000 entry=0x8000001070 sections=4 pages=5 imports=16`，`compat verified imports=16 calls=19 exit=0` |
| DLL 加载 | `LoadLibraryA("user32.dll")` 返回 `0x1000`；`GetProcAddress(module,"TextOutA")` 返回非零 stub 地址，冒烟程序把该地址 `transmute` 成函数指针并调用成功；串口 `library name=user32.dll handle=0x1000 status=ok` |
| 注册表 | `RegOpenKeyExA(HKLM, "Software\\Vantheor")` → `0x2000`；写入 `REG_SZ "win32"` 后读回 `kind=1`、`bytes=6`、字节一致；`compat services registry opens=1 set=1 queried=6` |
| 窗口 | `CreateWindowExA` 返回句柄 1；`window class=VantheorCompat title=Win32 GDI handle=1 status=created` |
| GDI | `BeginPaint` 返回 DC，`TextOutA(4,6,"GDI")` 后在 128×48 面上留下 45 个像素；`EndPaint` 打印 `gdi surface=128x48 pixels=45 checksum=0x2fc34b741f85f42c status=painted`，`compat services ... surface=` 与之一致 |
| 边界 | 只有 shim `VANTHEORC.dll` 的 16 个入口；注册表不落卷；窗口是离屏面、无消息循环/窗口过程/输入事件；无 NT 原生接口、SEH、DLL 重定位。**v3 已把导入扩到 23 并补上窗口类/消息循环/真实窗口过程调用，见本节上方记录；注册表、桌面合成器集成与 NT/SEH/重定位仍是边界** |

## 2026-12-10 后续迭代：Linux 兼容层服务（/proc、Unix 套接字、epoll、信号）

`boot-release` 的通用启动场景覆盖（`test_vm` → `check_serial` 顺序断言 + `linux_services` 正则）。

| 验收 | 实测结果 |
| --- | --- |
| `/proc` | `open("/proc/self/status")` → `read` 得 `Name:` 前缀；`open("/proc/cpuinfo")` → `read` 得 `processor` 前缀；`lseek(fd, 0, SEEK_SET)` 返回 0 且再读仍有数据；`close` 成功 |
| 描述符统计 | `VANTHEOR linux: compat services proc_opens=2 proc_bytes=160 unix_bytes=58 epoll_events=1 signals delivered=1 returns=1 handler=0x8000000c00` |
| Unix 套接字 | `socketpair(AF_UNIX, SOCK_STREAM)` 得到两个 fd，`write` 9 B 到一端、`read` 另一端得到 `unix-ping`；反方向再走 9 B 得 `unix-pong` |
| epoll | `epoll_create1` + `epoll_ctl(ADD, fd, EPOLLIN, data=0x12345678)`，写入后 `epoll_wait` 返回 1 且 data 标记一致（`epoll_events=1`） |
| 信号投递 | `rt_sigaction(SIGUSR1, handler)` + `kill(getpid(), SIGUSR1)`；串口出现 `VANTHEOR linux: signal handler entered`，处理函数把信号号写进 mmap 页，程序读回 10 才继续；`delivered=1 returns=1` 说明经 trampoline 的 `rt_sigreturn` 返回过 |
| 系统调用总数 | `VANTHEOR linux: compat verified syscalls=48 exit=0 mmap=0x8000040000 brk=0x8000102000 tid_cleared=1 random=16`，退出码 0 |
| 回归 | 通用启动场景 PASS；syscall 返回桩现在恢复全部参数寄存器，既有 23 项断言不受影响 |
| 边界 | `/proc` 11 个静态文件；Unix 套接字已有 `bind`/`listen`/`connect`/`accept` 路径名状态机；epoll 4 个独立实例、8 项、只报可读；信号仅 `SIGUSR1`；无 `clone` 线程与阻塞 futex |

## 2026-12-10 后续迭代：Linux 动态链接（共享库、PIE 与静态 TLS）

`boot-release` 在静态冒烟程序之后进入第二阶段，由内核内建加载器加载 `kernel/userland/linux_dyn_main.rs`（`ET_DYN`，`DT_NEEDED=libvn.so`）与 `kernel/userland/linux_dyn_lib.rs`（`-shared -soname libvn.so`）。两者都是构建期由 rustc + rust-lld 生成的真实产物，`kernel/build.rs` 把它们的 SHA-256 一并写进发行签名清单（`dyn`/`dynlib`），启动时逐项复算。

| 验收 | 实测结果 |
| --- | --- |
| 加载与重定位 | 串口 `VANTHEOR linux: dyn loaded entry=0x80000114b0 modules=2 pages=10 relocations=11 relative=1 glob_dat=7 jump_slot=1 absolute=0 tpoff=2 tls=24 tls_offset=-24`：两个模块各占 4 页，TLS 块 24 字节（`.tdata` 8 + `.tbss` 16），偏移为负（块尾即线程指针） |
| 五类重定位 | `relative` 来自可执行文件的指针表、`glob_dat` 覆盖 7 个数据/函数导入、`jump_slot` 来自 `call lib_add@PLT` 汇编桩、`tpoff` 是 `.so` 里两个 `@gottpoff` 访问器；`absolute=0` 说明夹具没有 `R_X86_64_64`，该分支存在但未被覆盖 |
| 静态 TLS 与 FS | `VANTHEOR linux: dyn modules=2 relocations=11 relative=1 glob_dat=7 jump_slot=1 tpoff=2 tls=24 value=0x1122334455667788 syscalls=2 exit=0`；`value` 是内核从自己装配的 TLS 页读到的 `.tdata` 初值，程序侧另用 `%fs:0` 读到同一魔数、`.tbss` 读回 0，任一不符即 `exit=1` |
| 程序自身判定 | 退出码 0 同时要求：`call_add_plt(3,4)==7`、`lib_add(1,1)==2`、`lib_dispatch(0)==0x22`（模块内相对重定位的指针表）、`LIB_STATE` 读 0x41 → `lib_bump()` 得 0x42、可执行文件指针表两项之和 0x42 |
| 失败路径 | `DT_NEEDED` 与被加载库 `DT_SONAME` 不一致、`r_offset + 8` 越出模块缓冲区、未知重定位类型、未解析符号都会让该阶段返回错误并停驻，不会带着半重定位镜像进 ring 3 |
| 宿主单元测试 | `cargo test -p vantheor-linux-abi` 9 项通过，其中 `parses_dynamic_tables` 用手写合成镜像覆盖 `DT_NEEDED`/`DT_SONAME`/`DT_HASH` chain 长度/`PT_TLS`/两张重定位表，`accepts_shared_object_without_entry` 覆盖 `ET_DYN` + `e_entry=0` |
| 边界 | 无用户态 `ld.so`/`glibc`、无 `PT_INTERP`、单 `DT_NEEDED`、不跑 `DT_INIT(_ARRAY)`、无 `IRELATIVE`/`COPY`/`TLS_GD`、`PT_GNU_RELRO` 未强制、无 `dlopen`/`dlsym`、无符号版本；只有构建期内嵌的这一对模块，未测外部发行版二进制 |

## 2026-12-10 后续迭代：HDA 采集通路

`hda_test` 启动两次：`-audiodev wav` 验证播放与宿主 WAV 波形，`-audiodev none` 验证采集 DMA。

| 验收 | 实测结果 |
| --- | --- |
| 控制器与编解码器 | `boot-hda` 照旧：`controller gcap=0x4401 out=4 in=4 codecs=0x0001`、`codec addr=0 vendor=0x1af4:0x0022`、功能组 `rates=0x000201fc formats=0x00000001` |
| 播放 | `VANTHEOR hda: stream dac=2 pin=3 format=0x11 tag=1 bytes=16000 lpib=… status=0x24 status_text=played`；宿主 `boot-hda.wav` 峰值 8000、2026 个样本、20 次过零 |
| 采集不可用的诚实边界 | `wav` 后端 `max_voices_in=0`，日志为 `VANTHEOR hda: capture adc=4 pin=5 status=unavailable reason=the input stream did not consume its buffer list`；测试只要求存在该证据行，不把它当成功录音 |
| 采集 DMA | `boot-hda-capture`（`-audiodev none`）：`VANTHEOR hda: capture adc=4 pin=5 format=0x11 tag=2 bytes=16000 lpib=8256 status=0x24 nonzero=0 host_input=silence`，输入描述符排空（状态位 0x04） |
| 无伪造样本 | `nonzero=0` 与 `host_input=silence` 必须同时成立；测试拒绝任何非零样本被标成静音、或静音被标成采集到声音 |
| 边界 | 单流单标签、轮询无流中断、无音量/静音 verb；`none` 后端只送静音，没有真实麦克风输入 |

## 2026-12-10 后续迭代：阻塞套接字 API

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

`qemu_command(..., network=True, host_forward=H, host_forward_guest=2325)` 把宿主端口转发到 guest 的
套接字监听端口；`socket_test` 同时占用宿主 2324 作为主动连接的对端。

| 验收 | 实测结果 |
| --- | --- |
| 描述符与监听 | 终端逐键键入 `socket open` / `socket bind 0 2325` / `socket listen 0`，串口依次 `VANTHEOR socket: op=open fd=0 status=ok`、`op=bind fd=0 port=2325 status=ok`、`op=listen fd=0 port=2325 backlog=1 status=ok` |
| 被动打开 | 宿主 `socket.create_connection(("127.0.0.1", H))` 后键入 `socket accept 0`，回复 `SOCKET ACCEPT FD=1 PEER=10.0.2.2:<port>`；串口 `op=accept fd=1 listener=0 port=2325 peer=10.0.2.2:<port> status=ok`，说明 SYN/SYN-ACK/ACK 由 guest 的 `socket_accept` 完成 |
| 接收 | 宿主发 14 B 后键入 `socket recv 1`，回复 `SOCKET RECV FD=1 BYTES=14 TEXT=SOCKET-PAYLOAD`，串口 `op=recv fd=1 bytes=14 status=ok` |
| 发送与关闭 | `socket send 1 SOCKET-REPLY` 让宿主收到 12 B（测试逐字节比对），`socket close 1` 后串口 `op=close fd=1 sent=12 received=14 status=ok`；宿主读到的字节与内核报告一致 |
| 主动打开 | guest `socket open` 后再 `socket connect <fd> 10.0.2.2 2324`，回复 `SOCKET CONNECT FD=<fd> LOCAL=<port>`，宿主 2324 监听线程收到该连接；串口 `op=connect fd=<fd> local=<port> peer=10.0.2.2:2324 status=ok` |
| 双向数据 | `socket send <fd> SOCKET-CLIENT-OK` 让宿主收到 16 B，宿主回 `SOCKET-SERVER-OK`；`socket recv <fd>` 回复 `SOCKET RECV FD=<fd> BYTES=16 TEXT=SOCKET-SERVER-OK`，`socket close` 后 `sent=16 received=16` |
| 汇总 | `socket status` 回复 `SOCKET FDS=… ACCEPT=1 CONNECT=1`，串口 `VANTHEOR socket: op=status fds=… inbox=… dropped=… opens=3 accepts=1 connects=1 sends=2 recvs=2 status=ok` |
| 回归 | `net_test` 照旧 PASS：`boot-net` 的 2323 被动打开、2324 主动连接、TLS 与 IPv6 断言不受套接字层影响；`service()` 只把非演示端口的 TCP 帧转交套接字收件箱 |
| 边界 | 单线程阻塞、8 个描述符、一次一个阻塞调用；无 `select`/`poll`/非阻塞、无监听队列（只接受第一个 SYN）、无套接字选项、无 UDP/IPv6 套接字；收件箱仅 4 帧 |

## 2026-12-10 后续迭代：NVMe 控制器、命名空间与以 NVMe 承载数据卷

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

`qemu_command(..., data_image=…, nvme=True)` 把第二块盘挂成 `-device nvme,drive=vhdata,serial=vantheor`
的命名空间（`boot-nvme` 场景用 8 MiB 空白镜像，两次启动）。

| 验收 | 实测结果 |
| --- | --- |
| 控制器与命名空间 | `VANTHEOR hw: nvme bar=0xc000004000 version=0x00010400 mqes=2047 nn=256 vid=0x1b36 ssvid=0x1af4 serial="vantheor" model="QEMU NVMe Ctrl" firmware="11.1.4"` 与 `VANTHEOR hw: nvme namespace id=1 sectors=16384 lba=512 status=ok`：IDENTIFY 的 SN/MN/FR 与 `NSZE`/`LBAF` 都来自设备返回的 4096 字节数据，容量按 512 B 扇区折算 |
| 队列建立 | `SET FEATURES`（FID=7）按完成项 DW0 校验实际分配，再建 qid=1 的 CQ/SQ：`VANTHEOR hw: nvme queues admin=16 io=16 iopairs=64 doorbell=0x1000 status=ready`；`iopairs=64` 是设备分配的队列对数，驱动只用其中一对 |
| 数据路径自检 | 探测期用 I/O 队列读命名空间 0 号扇区：`VANTHEOR hw: nvme io nsid=1 lba=0 bytes=512 sector0=0x00000000 status=ok`（空白盘读回全零，证明 PRP1、完成相位与状态字段都对） |
| 驱动注册 | `VANTHEOR drivers: match device=pci:00:02.0 driver=nvme version=1 priority=95 state=active cycles=… caps=mmio,dma bus_master=1`；清单行变为 `declared=12 signed=11 rejected=1 hybrid=ok`，`nvme-unsigned` 仍被拒 |
| 数据卷来源 | 第一次启动：`VANTHEOR persist: formatted seq=2 sectors=16384 source=nvme` → `VANTHEOR persist: state boots=1 slot=A pending=B result=staged saved=yes source=nvme`；`save nvme nvme-value` 回 `SAVED /home/nvme BYTES=10 DISK=YES` |
| 跨重启持久化 | 第二次启动不再格式化（无 `VANTHEOR persist: formatted`），`state boots=2 … source=nvme`，`cat nvme` 回 `reply="nvme-value"`，即写入经 `FLUSH` 落到 NVMe 介质 |
| 中断方式 | `VANTHEOR hw: nvme irq mode=polled vector=none note=no-msi-configuration`：本轮只有轮询，没有 MSI/MSI-X，日志明确写出 |
| 边界 | 单 I/O 队列对、单命令在飞、轮询完成；无命名空间管理、元数据、SGL、64 KiB 以上单命令、多控制器聚合；逻辑块大小非 512…4096 的 2 的幂的命名空间打印 `status=skipped reason=NVMe namespace block size is unsupported` 而不认领；没有实机 NVMe 验证 |

## 2026-12-09 后续迭代：浏览器 `<pre>`、等宽列表格与 `<style>` 样式表

| 项目 | 证据与判定 |
| --- | --- |
| 宿主单测（`vantheor-browser`，45 项） | 新增 8 项：`preformatted_keeps_whitespace_and_newlines`（两行文本、换行起新行、run 带 `EMPHASIS_CODE`、固定 8 px 左槽、第二行保留四个前导空格）、`preformatted_keeps_trailing_spaces`（`finish` 不裁 `<pre>` 尾随空格）、`table_rows_split_cells_and_bold_the_header`（`\t` 分隔、表头字符带粗体位、第二列 x 偏移 ≥190）、`table_merges_overflowing_cells_into_the_last_column`（第 5 个单元格并入第 4 列且 run 不越界）、`stylesheet_rules_colour_blocks_and_cells`（`p, h1` 与 `th` 选择器分别给块与单元格上色，`td` 不受 `th` 规则影响）、`inline_style_overrides_the_stylesheet`（同属性内联覆盖）、`linked_stylesheet_asset_is_applied_and_missing_ones_ignored`（`<link rel=stylesheet>` 命中资产后上色，缺失 href 不生效）、`unsupported_selectors_are_skipped`（`.lead`/`div` 规则不生效）、`script_bodies_are_never_rendered`（脚本体不进入文本）；全量 `test result: ok. 45 passed; 0 failed` |
| 解析与排版 | `Block::Preformatted` 在 `<pre>` 内逐字节复制（只解码实体，不折叠空白），`finish` 对 `<pre>` 跳过尾部空格裁剪；排版给 8 px 左槽，`emit` 给 run 补 `EMPHASIS_CODE` 位，因此合成器按代码样式画底色与边框。`Block::TableRow` 由 `<tr>` 打开，`<td>`/`<th>` 以 `\t` 分隔写进同一节点（`<th>` 的字符带 `EMPHASIS_BOLD`）；排版按 `MAX_TABLE_COLUMNS=4` 等分列宽，每列在 `left+4..right-4` 内独立换行，行高取最高单元格；第 5 个及以后的单元并入最后一列。`Document::parse_sheet` 读内联 `<style>`，`parse_with_sources` 另按 `<link rel="stylesheet" href>` 在调用方给的样式资产表里找同一语法（内核为 `/media/site.css`）；选择器只接受元素名（`h1`/`h2`/`p`/`li`/`pre`/`tr`/`td`/`th`/`hr`）与 `*`，规则按源码顺序合并，`style` 属性覆盖同名字段；`<script>` 体整体跳过 |
| 启动自检 | 新增内置页 `about:layout`（`<link>` 指向编入镜像的 `/media/site.css`，`<style>` 给 `h1`/`th`/`td` 上色，一个三行 `<pre>`，一张三行两列表格）；串口 `VANTHEOR browser: pages=6 nodes=39 lines=101 links=3 missing=0 … colours=8 coloured=12 … inputs=1 pre=29 table_rows=3 table_cells=6 sheets=6 parsed=0 layout=ok`，`main` 断言 `pre_bytes>=20`、`table_rows>=3`、`table_cells>=6`、`sheets>=4`，任一不成立即停机 |
| 像素证据 | `browser_test` 在样式页之后新增 `browse about:layout` 与截图；对页区（267,309,490,240）逐像素统计：标题色 `#f0a35e` 1575 像素、表头色 `#38bdf8` 950 像素、表体色 `#e6edf3` 816 像素、`<pre>` 的链接样式表颜色 `#f7b267` 1070 像素（`layout_px=4411`），证明内联样式、`<link>` 资产、`<pre>` 与表格都进入帧缓冲，而不只是解析成功 |
| 回归 | `PASS boot-browser -> build/boot-browser.serial.log pages=6 nodes=39 lines=101 links=3 missing=0 images=2 colours=8 rules=4 page_lit=11310 heading_px=1152 image_px=4608 style_px=2008 rule_px=1470 layout_px=4411 net_px=4028 net_rule_px=1960 net_body=296 refusal=connect-timeout`；页面打开序列、标题序列、回复序列与链接/图片计数同步加入 `about:layout` |
| 边界 | `<pre>` 长行仍按空格/单词换行（无横向滚动与 `white-space` 其它取值）；表格无 `colspan`/`rowspan`/边框/列宽声明，列宽恒等分；`<style>`/`<link>` 必须出现在被作用元素之前（单遍解析），`<link>` 只解析已编入镜像的样式资产、不联网抓取；没有 class/id/后代/属性选择器、`@` 规则、样式继承与优先级；`<script>` 完全不执行，也没有 DOM 或事件模型 |
| 全量回归 | `python tools\vantheor.py test --timeout 60`：宿主单测 + `PASS selfhost 固定点成立` + 40 条 QEMU 场景共 41 行 PASS，退出码 0，日志 `build/regression.log`；`vantheor-browser` 45 项、`boot-browser` 场景与新增 `about:layout` 截图断言均在内 |

## 2026-12-09 后续迭代：日常可用性（复制/删除、管道与重定向、时钟与电源）

| 项目 | 证据与判定 |
| --- | --- |
| 宿主场景 | 新增 `daily_test`（`PASS boot-daily -> build/boot-daily.serial.log copy=1 delete=1 redirect=2 pipe=2 clock=1 battery=1`），一块全新数据盘，所有命令由 QEMU `sendkey` 逐键键入后回车 |
| 复制 | `cp daily daily-copy` 回复 `COPIED /home/daily /home/daily-copy BYTES=10 DISK=YES`，串口 `VANTHEOR files: copy from=/home/daily to=/home/daily-copy bytes=10`；随后 `cat daily-copy` 回复 `base-value` |
| 删除 | `rm daily-copy` 回复 `REMOVED /home/daily-copy DISK=YES`（`VANTHEOR files: delete path=/home/daily-copy disk=1`），再次 `cat daily-copy` 得 `vfs: no such file`；`fs::remove_persistent` 同时调用 `persist::volume_remove`，删除会提交卷元数据块，所以重启后文件不会复活 |
| 重定向 | `echo alpha > /home/notes` 串口 `VANTHEOR shell: pipeline stages=1 bytes=6 redirect=/home/notes append=0 status=ok`，回复 `REDIRECT /home/notes BYTES=6 DISK=YES`；`echo beta >> /home/notes` 为 `bytes=11 append=1` |
| 管道 | `cat /home/notes | grep beta` 回复 `beta`；`cat /home/notes | wc` 回复 `LINES=2 WORDS=2 BYTES=11`；两者串口都是 `stages=2 … append=0 status=ok`，说明上一段输出真的成为下一段的标准输入 |
| 文件管理器 | 启动自检在 `/` 建一个 7 字节探针文件，选中后调用 Files 窗口的复制与删除路径：串口 `VANTHEOR files: copy from=/files-probe to=/home/files-probe.copy bytes=7`、`VANTHEOR files: delete path=/files-probe disk=0`，汇总行 `VANTHEOR apps: files copy_bytes=7 delete=1 readback=1`；`main` 断言字节数、删除结果、回读内容与源路径消失 |
| 时钟 | 面板不再写死 `12:00`：`VANTHEOR desktop: panel clock=17:43 source=AC battery=0 percent=unknown`（每次启动的实际 UTC 时间），终端 `clock` 回复 `CLOCK UTC=HH:MM:SS SOURCE=CMOS`；两者都来自 CMOS 读数加 100 Hz tick |
| 电源 | `hw::acpi::has_battery` 扫 DSDT 的 `PNP0C0A`（EisaId 小端 `41 d0 0c 0a` 与字符串两种编码）；串口 `VANTHEOR power: battery present=0 source=ac percent=unknown`，终端 `battery` 回复 `BATTERY ABSENT SOURCE=ac PERCENT=UNKNOWN` |
| 边界 | 管道无引号/转义/变量/子 shell/`2>&1`，`grep` 只做子串匹配，重定向单文件且上限 1024 B；`cp`/`mv` 不保留元数据、不复制目录；`rm` 无回收站/递归；QEMU 无电池模型且内核无 AML 解释器，因此只能证明「无电池时如实报 absent」，有电池时也只报存在、电量为 unknown；面板时钟随重绘更新，无秒针、无 NTP |
| 全量回归 | `python tools\vantheor.py test --timeout 60`：宿主单测 + `selfhost 固定点成立` + 40 条 QEMU 场景 PASS（新增 `boot-daily`），无 `ValueError`。过程中修掉两处真实问题：`boot-volume` 第二次启动在挂载已有数据卷时栈溢出（引导栈 64 KiB → 128 KiB），以及文件管理器自检残留 `/home/files-probe.copy` 改变 `boot-storage` 的数据槽位计数（自检结束删除该副本） |

## 2026-12-09 后续迭代：锁屏、口令与一次性码

| 项目 | 证据与判定 |
| --- | --- |
| 宿主场景 | 新增 `login_test`（`PASS boot-login -> build/boot-login-2.serial.log lockout=3 mfa=1 idle-lock=1`），两次启动 |
| 锁定与失败计数 | 终端键入 `lock` 后串口 `VANTHEOR session: locked reason=command`；错误口令依次打印 `VANTHEOR login: deny user=admin failures=1 locked=1`、`failures=2`，第三次由锁定账户拒绝并打印 `VANTHEOR login: lockout user=admin failures=3 locked=1` |
| 一次性码 | 第二次启动输入正确口令 `Adm1n-Pass` 得到 `VANTHEOR login: challenge user=admin step=… code=NNNNNN`；`login_test` 从串口读回这 6 位码并逐键输入，随后 `VANTHEOR session: login ok user=admin mfa=1`，再键入 `uptime` 正常执行 |
| 空闲锁屏 | `login timeout 2` 后约两秒串口出现 `VANTHEOR session: locked reason=idle`，无需任何输入 |
| 合成器 | 锁屏时 `gfx::paint` 改画全屏 `draw_lock` 面板（口令/一次性码阶段、掩码后的输入、提示与锁定信息），会话把按键先交给锁屏状态机 |
| 账户隔离 | 锁屏使用 `vantheor_account::Users` 的独立实例，不复用启动自检那张会故意失败、锁定并登出的账户表，因此自检的历史不会泄漏到用户会话 |
| 边界 | 开机不强制登录（桌面先进入会话，锁屏由 `lock`、空闲或 API 抬起）；只有一个 `admin` 账户，开发口令写死在开发构建里；没有账户管理/改密/切换会话、没有持久化失败计数；开发构建在正确口令后把一次性码打到串口，生产构建必须带外下发；空闲计时基于 100 Hz 调度 tick，不是硬件看门狗 |

## 2026-12-09 后续迭代：窗口缩放、可拖滚动条与 Alt+Tab

| 项目 | 证据与判定 |
| --- | --- |
| 边缘缩放 | 启动自检在真实输入队列上按下终端窗口右下角（同时命中右边与下边带）并分三步拖动 −40,−24；串口 `VANTHEOR apps: window resize steps=3 from=640,360 to=600,336`，`main` 断言两步位移与步数 |
| 滚动条拖动 | 打开 `about:home` 后取 `browser::scrollbar` 报告的同一条轨道，按下滑块拖到轨道底部；串口 `VANTHEOR browser: scrollbar drags=3`，页面滚动偏移改变而链接未被触发 |
| Alt+Tab | `alt_key(0x0f)` 经输入队列进入管理器，串口 `VANTHEOR wm: focus ring window=VANTHEOR TERMINAL alt=1`；Alt 由扫描码 0x38 跟踪并随事件携带 |
| 最大化记忆 | 既有 `VANTHEOR wm: controls maximize=1 … restore=2 geometry=true` 仍通过（`restore` 槽位保存浮动几何） |
| 回归 | `boot-browser` 单场景 PASS；新增断言并入 `main` 的 app session 检查 |

## 2026-12-09 后续迭代：可写持久化（设置、主题、用户文件与书签）

| 项目 | 证据与判定 |
| --- | --- |
| 设置落盘 | `boot-persistence` 第一次启动：`theme` → `VANTHEOR settings: saved theme=light accent=0 bytes=21 reason=theme status=ok`；`accent` → `saved theme=light accent=1 bytes=21 reason=accent status=ok`；两次保存都写到数据卷 `/home/settings`（`theme=light\naccent=1\n`，21 字节） |
| 用户文件 | 同一场景 `save note persistent-value` → `VANTHEOR session: command="save note persistent-value" reply="SAVED /home/note BYTES=16 DISK=YES"`，说明 ramfs 与卷同时写入 |
| 书签 | `bookmark add about:memory` → `VANTHEOR bookmark: saved count=1 url=about:memory` |
| 重启读回 | 第二次启动（同一数据盘）：`VANTHEOR settings: loaded theme=light accent=1 bytes=21 path=/home/settings`、`VANTHEOR browser: bookmarks loaded=1 bytes=13`；`bookmark list` 回复 `BOOKMARKS 1` 并输出 `VANTHEOR bookmark: index=1 url=about:memory`；`cat note` 回复 `persistent-value`，同一行 `theme=LIGHT` 证明加载的主题已应用 |
| 断电恢复 | 卷元数据双块：`crates/vantheorfs` 的 `commit` 写另一块并递增序号，`read_image` 取序号最大的有效块；被中断的写入只会丢弃本次更新，不会产生半份元数据（宿主侧已有对应单测） |
| 启动探针隔离 | `apps::session` 会按 Settings 的键，因此强制暗色开始、结束恢复加载值，并在自检期间由 `apps::selftest_active` 抑制 `settings::persist`；`main` 的强调色重绘探针在 `compose::verify` 之后恢复加载的强调色。两次启动的 `settings: loaded` 行与 `apps: session` 行可对照 |
| 边界 | 设置文件整文件重写（非跨文件事务），只有主题与强调色；书签只有 URL；单文件 16 KiB，卷满返回错误 |
| 回归 | 新增 `persistence_test`；与 `boot-browser`、`boot-browser-input` 单场景连跑均 PASS |

## 2026-12-09 后续迭代：浏览器表单、地址栏与书签持久化

| 项目 | 证据与判定 |
| --- | --- |
| 宿主单测（`vantheor-browser`，36 项） | 新增 4 项：`input_fields_carry_their_name_and_submit_target`（`<input name="q" action="about:search">` 产生一个 `Block::Input`，节点文本是 `q`，`Document::action` 解出 `about:search`）、`input_without_target_falls_back_to_the_page`（无 `action` 时目标为 `None`）、`layout_positions_inputs_and_hit_tests_them`（矩形高 22 px、位于前后段落之间、`input_at` 命中矩形内且不命中矩形外与链接命中）、`input_width_is_capped_and_inputs_are_limited`（栏宽 500 时字段封顶 260 px，5 个 `<input>` 只排 4 个）；全量 `test result: ok. 36 passed; 0 failed` |
| 自检计数 | `boot-browser` 串口 `VANTHEOR browser: pages=5 nodes=34 lines=88 links=3 anchors=3 glyphs=… missing=0 … inputs=1 … layout=ok`：新增的 `about:search` 页带来一个输入框和一个书签链接，自检断言每个输入框都有非空名字、目标地址可解析、解析出的输入框全部被排版 |
| 输入框提交（真实按键） | `boot-browser-input` 第一次启动：`browse about:search` 报告 `VANTHEOR browser: input index=0 rect=… name=q action=about:search`；`browse click <中心>` 命中后打印 `VANTHEOR browser: focus field=input index=0`；宿主用 QEMU `sendkey` 逐键输入 `vantheor` 并回车，串口得到 `VANTHEOR browser: submit kind=input url=about:search?q=vantheor` 与 `VANTHEOR browser: open page=about:search?q=vantheor …`，说明字符进入焦点缓冲、GET 查询串由 `<name>=<value>` 拼出并由运行时页面渲染 |
| 地址栏导航（真实按键） | 同一场景：`browse about:home` 聚焦浏览器窗口，`sendkey ctrl-l` 打印 `VANTHEOR browser: focus field=address`，逐键输入 `about:security` 后回车，串口得到 `VANTHEOR browser: submit kind=address url=about:security` 与 `open page=about:security …`；页面切换不依赖任何 `browse <url>` 命令 |
| 书签落盘与重启 | 第一次启动 `bookmark add about:security` → `VANTHEOR session: command="bookmark add about:security" reply="BOOKMARK ADDED 1"` 与 `VANTHEOR bookmark: saved count=1 url=about:security`；第二次启动（同一数据盘镜像）先打印 `VANTHEOR browser: bookmarks loaded=1 bytes=15`，`bookmark list` 回复 `BOOKMARKS 1` 并输出 `VANTHEOR bookmark: index=1 url=about:security` |
| 合成器 | 地址栏获得焦点时边框换成强调色并画光标；页内输入框画底色、边框（焦点态用强调色）、已输入文本与光标（`gfx::draw_browser` 的 `view.input_count`/`input_text` 路径） |
| 边界 | 只有块级 `<input name action>`；无 `<form>`、无 method 选择（固定 GET）、无密码/复选/下拉/多行、无校验与自动完成；地址栏 Ctrl+L 清空重输，无选择/粘贴/前进后退按钮；书签只有 URL、最多 8 条、整文件重写（非原子）；页面输入框最多 4 个、单值 96 字节；`about:bookmarks` 的链接只能打开已知地址 |
| 回归 | 新增 `browser_input_test`（两次启动，独立数据盘）。`boot-browser` 与 `boot-browser-input` 单场景均 PASS，随后全量回归见下一条 |

## 2026-12-09 后续迭代：浏览器 HTTP 客户端（`crates/http` 与 `http://` 页面）

| 项目 | 证据与判定 |
| --- | --- |
| 宿主单测（`vantheor-http`，15 项） | URL 拆分与默认端口/路径、大小写不敏感的 scheme、拒绝 `https://`/`about:`/空主机/userinfo/IPv6 字面量/空端口/70000/`8o80`、点分十进制校验（少段/多段/256/域名/空段）、`Host` 带端口与省略默认端口、请求缓冲不足报 `buffer-too-small`、状态行与头解析、头名大小写不敏感且值去空白、头部无空行报 `truncated-head`、坏状态行/无冒号头/非数字长度、chunked 拒绝、无长度正文读到末尾、短正文按到货字节截断；`test result: ok. 15 passed; 0 failed` |
| 抓取证据 | `boot-browser` 串口 `VANTHEOR http: get url=http://10.0.2.2:61122/ host=10.0.2.2:61122 status=200 received=380 body=296`：请求真的经 e1000 的阻塞 TCP 连到宿主 `10.0.2.2:<port>`，380 字节响应里 296 字节按 `Content-Length` 归为正文 |
| 宿主侧证据 | `browser_test` 的宿主 HTTP 线程记录到 `GET / HTTP/1.0\r\nHost: 10.0.2.2:61122\r\n…`，即内核发出的请求行与 `Host` 头与日志一致；测试在 QEMU 结束后断言请求前缀，避免「只在自己的日志里成功」 |
| 渲染证据 | `VANTHEOR browser: open page=http://10.0.2.2:61122/ nodes=4 lines=6 links=0 images=0 link0=none` 与回复 `BROWSE PAGE=http://10.0.2.2:61122/ NODES=4 LINES=6 LINKS=0`：响应正文被同一套 HTML 子集解析成 4 个块节点、6 个文本 run；标题栏 `VANTHEOR wm: title kind=browser text="Network page" bytes=12` |
| 像素证据 | `net.ppm` 页面区（`267,309,490,240`）统计到 `#7c4dff` 正文 4028 像素、`#a3e635` 规则 1960 像素（正好 `4 × 490`，与文档 `height:4px` 一致）、标题绿 ≥80；说明抓取到的字节真的进了排版与合成器，而不是只改了状态 |
| 失败页证据 | `browse http://10.0.2.2:1/` → `VANTHEOR http: get url=http://10.0.2.2:1/ status=failed stage=connect reason=connect-timeout`、`VANTHEOR browser: open page=http://10.0.2.2:1/ nodes=5 lines=7 links=0 images=0 link0=none`、回复 `BROWSE PAGE=http://10.0.2.2:1/ NODES=5 LINES=7 LINKS=0`、标题 `Network error`；错误页截图里标题绿与正文都上屏（`error_heading ≥ 80`、`error_lit ≥ 200`） |
| 脚本步骤 | `browser_test` 增加内置 HTTP 服务线程与两步 `browse`；因为 `browse` 会把键盘焦点交给浏览器窗口，新增 `tab` 动作在「样式页截图之后」「网络页截图之后」把焦点交回 Shell；截图都放在 Tab 之前，否则终端窗口会抬到页面上方（第一次把 Tab 放在截图前，样式页统计 `pink=0 rule=0`）。截图改由 `capture` 完成：连续两次 `screendump` 的页区完全一致且含 ≥300 个正文字素像素才接受，否则重拍到 16 次——首次全量回归正是抓到「窗口已画、页面未画」的半帧（`same=0 lit=117600 heading=0`，页区全是 `window_bg` 与阴影），像素断言本身未放宽。回复序列与标题序列各增加两项，`open` 序列仍只匹配 `about:` 页 |
| 边界 | 只支持明文 `http://` 与点分十进制主机；无重定向/cookie/认证/代理/缓存/分块/压缩；请求在会话线程内阻塞，期间不重绘；响应截到 4 KiB、解析器只留 2 KiB 文本；`http` 页里的链接只有 `about:` 目标可导航；QEMU 用户态网络对关闭端口静默丢弃，所以失败原因是 `connect-timeout`（真实 RST 才报 `connect-refused`） |
| 回归 | `vantheor-http` 已加入 `host_tests` 的 `-p` 列表（15 项）；全量 `python tools\vantheor.py test --timeout 60` 为 **36 条 PASS**（`selfhost` 固定点 + 35 个 QEMU 场景，共 37 行 PASS——`boot-release-keys` 两次启动各一行），退出码 0；本轮完整输出（去 ANSI）保存在 `build/regression.log` |

## 2026-12-09 后续迭代：浏览器 CSS 子集（`style` 属性与像素差分）

| 项目 | 证据与判定 |
| --- | --- |
| 宿主单测（`vantheor-browser`，32 项） | 新增 6 项：`style_colour_reaches_characters_and_the_palette`（`color:#ff5ac8` 进入字符样式字节、`palette` 可取回 `0x00ff5ac8`、颜色不泄漏到后继块）、`short_hex_is_expanded_and_bad_values_degrade_to_default`（`#0f0` 展开为 `0x0000ff00`，`color:red`/`text-align:justify`/`margin:auto`/`padding:5em` 全部忽略且左边界仍为 0）、`text_align_moves_the_line_start`（左=0 < 居中 < 右对齐，且右对齐行尾正好贴齐栏宽）、`margin_and_padding_shift_the_block_and_its_successor`（首行 x=4、y 下移 ≥10 px，后继段也被推下）、`divider_thickness_and_colour_reach_the_layout`（`height:4px` 的规则宽 300、色槽解出 `0x0038bdf8`，且位于两段之间）、`dividers_default_to_one_pixel_in_the_default_colour`（无样式 `<hr>` 为 1 px、色槽 0、不产生文本 run）；全量 `test result: ok. 32 passed; 0 failed` |
| 自检计数 | `boot-browser` 串口 `VANTHEOR browser: pages=4 nodes=29 lines=80 links=2 anchors=2 glyphs=1288 missing=0 bold=35 italic=34 code=10 images=2 bitmap_px=4608 colours=2 coloured=2 centred=2 rules=3 width=420 widest=420 parsed=0 layout=ok`：两个颜色被 intern、两处 run 带显式颜色、两个块非左对齐、三条规则（首页/安全页/样式页各一），自检同时断言每个 run 色槽可解析、规则不越栏且 ≤12 px |
| 样式页 | `VANTHEOR browser: open page=about:style nodes=6 lines=5 links=0 images=0 link0=none`：`h1` + 三段 `p` + `hr` + 默认段落共 6 个节点，5 个文本 run，无链接无图片 |
| 像素差分 | `PASS boot-browser … style_px=2008 rule_px=1470`：样式页截图里 `#ff5ac8` 共 2008 像素并分成两条行带（同一句「Colour and padding」出现两次），第二带最左像素比第一带右移 ≥20 px（`text-align:center` 生效），`#38bdf8` 规则正好 `3 × 490 = 1470` 像素（`height:3px` 与文档颜色都到达帧缓冲）；首页截图仍通过 `page_lit=11310 heading_px=1152 image_px=4608` 的原有检查，说明新增绘制没有破坏旧页面 |
| 脚本步骤 | `browser_test` 增加第 10 步 `browse about:style` 与一张额外 `screendump`（新增 `shot` 动作）；`browse home` 会把键盘焦点交给浏览器窗口，所以截图后补一次 Tab 才把命令敲进 Shell（第一次没补，串口停在 `browse home` 之后，`wait_for_count` 超时报 `command="browse about:style"`）；`open` 序列扩展为 `home×3 → security → home → style`，回复与标题序列各多一条 |
| 边界 | 只读 `style` 属性：无选择器/层叠/样式表/继承链；`margin`/`padding` 只有整体写法、只认 px、封顶 24 px；颜色只认 `#rgb`/`#rrggbb`；`text-align` 只作用于文本行；规则最多 8 条、最厚 12 px；无 `border`/`background`/圆角/虚线，`<span>` 与行内 `style` 未实现 |
| 回归 | `vantheor-browser` 在 `host_tests` 的 `-p` 列表内（32 项）；全量 `python tools\vantheor.py test --timeout 60` 为 **36 条 PASS**（`selfhost` 固定点 + 35 个 QEMU 场景），退出码 0；`build/regression.log` 保留完整输出 |

## 2026-12-09 后续迭代：浏览器图片（PPM/RLE 解码与像素断言）

| 项目 | 证据与判定 |
| --- | --- |
| 宿主单测（`vantheor-browser`，26 项） | 新增 11 项：`decodes_binary_ppm_with_comments`（`P6` + `#` 注释 + 双色像素逐值核对）、`decodes_run_length_bitmap`（`VRL1` 行程展开）、`rejects_truncated_payloads`、`rejects_bad_headers_and_overruns`（`P3`/零宽/16 位 maxval/行程越界/尾随字节全部拒绝）、`refuses_bitmaps_over_the_capacity`（97 宽或 97 高）、`failed_decode_clears_the_bitmap`、`checksum_is_stable_and_content_sensitive`、`image_tags_become_block_nodes_with_intrinsic_size`、`unknown_or_malformed_images_are_dropped`、`layout_reserves_the_image_rectangle`、`wide_images_shrink_to_the_column`（4×2 在 2 px 栏宽下缩为 2×1）；全量 `test result: ok. 26 passed; 0 failed` |
| 解码证据 | `boot-browser` 串口 `VANTHEOR browser: image src=/media/logo.ppm format=ppm width=64 height=48 pixels=3072 encoded=9229 checksum=0x64f1b885` 与 `… src=/media/stripes.rle format=rle width=48 height=32 pixels=1536 encoded=136 checksum=0xb7209325`：两种格式都由构建期生成的字节解码，尺寸、像素数与编码长度自洽，校验和覆盖宽高与全部 RGB 三元组 |
| 解析与排版 | `VANTHEOR browser: pages=3 nodes=23 lines=77 links=2 anchors=2 glyphs=1196 missing=0 bold=35 italic=34 code=10 images=2 bitmap_px=4608 width=420 widest=420 parsed=0 layout=ok`：首页两个 `<img>` 成为块级节点，`images=2` 与布局矩形数一致，`bitmap_px=4608` 等于 64×48+48×32，图片矩形不越 420 px 栏宽（`selftest` 内部断言） |
| 绘制证据 | `boot-browser` 对 `screendump` 的页面区（`267,309,490,240`）逐像素统计：背景 `#070b10` 占多数、非背景 11310 像素、标题绿 1152 像素，四个图片色块分别命中 `1536/1536/768/768` 像素（`image_px=4608`），说明解码后的位图真的经 `Canvas::bitmap` 写进了帧缓冲，而不是只在串口报告 |
| 打开与图片数 | `VANTHEOR browser: open page=about:home nodes=9 lines=31 links=2 images=2 link0=14,254,168,19`，切到安全页为 `… images=0 link0=none`；脚本断言五次打开的图片数序列为 `2,2,2,0,2`，导航与历史栈行为不变 |
| 键盘滚动与真实点击 | 图片把链接推到折叠线下方，脚本改用浏览器窗口的 PageDown：串口 `VANTHEOR browser: scroll offset=180`（视口 240 的四分之三）；随后 `pointer_sweep` 把指针送到「链接矩形中心 − 滚动量」处，出现 `hover page=about:security link=0` → `mouse_button 1/0` → `click page=about:security`，并断言真实 `button pressed=1` 行先于第一条 click 行。命令路径用日志里的矩形中心 `browse click <x> <y>`，两条路径仍共用 `browser::click` |
| 命令回复 | 八步回复按新顺序逐条匹配：`browse`→home(NODES=9)、`browse back`→home、`browse click`→security(NODES=8)、`browse back`→home、`browse forward`→security、`browse about:nowhere`→`BROWSE FAILED no such page`、`browse home`→home；标题序列仍为 `VANTHEOR Home → Security model → …` 七次加载 |
| 边界 | 只实现 `P6` 与 `VRL1`，`P3`/16 位样本/PNG/JPEG/GIF 未实现；缩小方向最近邻、无平滑与 alpha；图片必须完整落在页区内才画（半滚动即整块消失）；资产随内核镜像编译、不能从卷或网络加载；`<img>` 为块级元素，无行内图文混排；单文档 ≤4 张、单张 ≤96×96 |
| 回归 | `vantheor-browser` 已加入 `host_tests` 的 `-p` 列表（此前只在单场景手跑），26 项全过；全量 `python tools\vantheor.py test --timeout 60` 为 **36 条 PASS**（`selfhost` 固定点 + 35 个 QEMU 场景），宿主单测全部 `test result: ok`，退出码 0；`build/regression.log` 保留完整输出 |

## 2026-12-09 后续迭代：生产发行密钥与清单篡改拒绝

| 项目 | 证据与判定 |
| --- | --- |
| 密钥生成 | `python tools\keys\new_release.py` → `VANTHEOR keys: source=production ed25519=6480f37f3c77f54d root=7738d78018172eff`；`tools/keys/release/` 下生成 2 份种子（0600，`.gitignore` 排除）与 2 份公钥（入库） |
| 构建期交叉校验 | `kernel/build.rs` 用 Python 写出的公钥与 Rust 侧 `ed25519::public_key`/`Signer::from_seed` 的派生结果逐字节比对，不一致即 panic；首次构建通过说明两套派生一致。旧清单哈希与本次不同不影响验签（LMS 根按构建期 epoch 派生，链内自洽） |
| 生产密钥生效 | `build/boot-release-keys.serial.log`：`VANTHEOR release: signature hybrid ed25519+lms-sha256-m32-h5 verify=ok signer=6480f37f3c77f54d root=a6456a93bac3cf08 manifest=1488 bytes volume_digests=12 keys=production`，`signer` 与 `release_ed25519.pub` 前 16 位一致；`certificate leaf serial=2 … ed25519=6480f37f3c77f54d` 同值 |
| 开发回退 | 把两份生产种子临时移开重建：`PASS boot-fallback`，串口 `signer=a5812e7f1b837811 root=6b2bdf17c8bdb067 … keys=development`，且构建打印 `cargo:warning=… run tools/keys/new_release.py before shipping an image`；恢复种子重建后回到 `keys=production` |
| 清单篡改拒绝 | `tamper_release_manifest` 把镜像里 `linux=<64 hex>` 的首位十六进制数字改掉（偏移 `0x2d6ddd`），启动串口仍先 `certificate root serial=1 … verify=ok`、`certificate leaf serial=2 … verify=ok`，随后 `VANTHEOR kernel: error: release: manifest ed25519 signature invalid` 并停驻；脚本断言该日志里既无 `VANTHEOR release: signature hybrid` 也无 `VANTHEOR session: ready`，并且有 `VANTHEOR kernel: boot checks passed`（证明失败发生在验签而不是加载） |
| 审计密钥分离 | `AUDIT_SIGNER_SEED` 改为 `SHA-256("vantheor-audit-signer/1"‖发行种子)`，配套 `AUDIT_PUBLIC_KEY`；`boot-audit` 三次启动（`reboot`/`reboot`/`shutdown`）仍 `restore records=… signature=ok status=ok`、`rotated=1`，说明审计落盘/回读用的是新密钥对且自洽；镜像里不再包含发行种子本身 |
| 场景位置 | `release_test` 在 `run_tests` 末尾（`audit_test` 之后）执行两条启动：正常镜像断言密钥来源，篡改镜像断言拒绝 |
| 边界 | 无 HSM/TPM 封装、无离线签名站与证书吊销；审计密钥随镜像分发（可伪造审计日志，不能伪造发行清单）；`archive/` 只是本地轮换记录；开发 TLS CA 不随发行密钥轮换 |
| 回归 | 全量 `python tools\vantheor.py test --timeout 60` 为 **36 条 PASS**（`selfhost` 固定点 + 35 个 QEMU 场景，新增 `boot-release-keys`/`boot-release-tamper` 两条启动），宿主单测全部 `test result: ok`，退出码 0、无超时；`build/regression.log` 保留完整输出 |

## 2026-12-09 后续迭代：内核熵池（RDRAND + SHA-256 计数器模式发生器）

| 项目 | 证据与判定 |
| --- | --- |
| 宿主单测（`vantheor-entropy`，8 项） | `same_seed_gives_the_same_stream`、`different_seed_gives_a_different_stream`、`consecutive_fills_differ`、`absorbing_again_changes_the_stream`、`output_length_may_be_short_or_unaligned`、`unseeded_pool_says_so`（`seeded()=false` 但仍出字节）、`rekeying_changes_the_fingerprint`、`blocks_within_one_fill_are_distinct`；全量 `test result: ok. 8 passed; 0 failed`，并已加入 `host_tests` 的 `-p` 列表 |
| 启动证据 | `boot-net` 串口 `VANTHEOR entropy: sources=rdrand,tsc,clock,stack rdrand=4 absorbed=4 fingerprint=47864bf9 output=32 health=ok`：四类样本各被吸收一次（4 次 `absorb`）、RDRAND 给出 4 个 64 位字（32 字节）、输出 32 字节、fingerprint 是单向摘要前 4 字节 |
| 非确定性 | 同一镜像三次启动的 fingerprint 分别是 `dd3ac2f9`、`47864bf9`、`45374e8a`，说明池状态随启动样本变化，不是常量输出 |
| 指令可用性门控 | 首个版本直接执行 RDRAND，QEMU 默认 `qemu64` 模型没有该指令，启动串口出现 `VANTHEOR kernel: fatal exception vector=6 rip=0x…` 且 `VANTHEOR session: ready` 再未出现（`net_test` 报 `timed out waiting for 'VANTHEOR session: ready'`）。现在 `kernel/src/hw/rdrand.rs` 先读 CPUID leaf 1 的 ECX bit 30，只有位为 1 才调用 `_rdrand64_step`；`tools/vantheor.py` 同时给 QEMU 加 `-cpu qemu64,+rdrand`，两处改动后 `boot-net` 通过 |
| 初始化顺序 | 时钟与熵池原来在 gfx 自检之后初始化，而网络/TLS 演示发生在 `hw::init` 里，等于 TLS 从一个未播种的池里取随机数。现在两者都移到 `hw::init` 之前，串口顺序为 `heap self-test passed` → `clock:` → `entropy:` → `hw: pci devices=`；`BOOT_TAIL` 的有序断言同步前移这两行（第一次没改就报 `missing or unordered marker 'VANTHEOR clock: source=cmos utc='`） |
| 使用方 | TLS 行从 `random=tsc` 变为 `random=csprng`；`boot-release` 的 `VANTHEOR linux: compat verified syscalls=23 … random=16`（`getrandom` 改走池）、`account: users=2 …`、`package: summary …`、`ota: delta … verified=1` 全部照旧通过，说明换源没有破坏签名与认证路径 |
| BOOT_TAIL | `VANTHEOR entropy: sources=` 作为前缀行进入 `BOOT_TAIL`，34 个 QEMU 场景逐条断言；`boot-net` 额外断言来源三元组、`rdrand=4`、`absorbed=4`、`output=32`、`health=ok` |
| 边界 | SHA-256 计数器模式构造，不是 NIST SP 800-90A Hash_DRBG、未认证、不声称预测抗性；只在启动吸收一次，没有按请求重播种、熵估计与启动后健康测试；`fill` 在未播种时仍产出字节；`-cpu qemu64,+rdrand` 只是 TCG 模型开关，物理机 RDRAND 未验证 |
| 回归 | 全量 `python tools\vantheor.py test --timeout 60` 为 **35 条 PASS**（`selfhost` 固定点 + 34 个 QEMU 场景），宿主单测全部 `test result: ok`，退出码 0、无 `ValueError`/超时 |

## 2026-12-09 后续迭代：浏览器窗口与 HTML 子集引擎

| 项目 | 证据与判定 |
| --- | --- |
| 宿主单测 | `vantheor-browser` 12 项：块级解析与文本区间、列表/分隔线、实体与字符引用（`&lt;`、`&#65;`、`&#x42;`、`&nbsp;`）、跨行内标签的空白折叠、链接去重与 `href`、未闭合标签、按词换行（每行 `text_width ≤ 栏宽`）、超长词内断行、链接矩形命中自己且空白处不命中、标题行高于正文行、空文档/零宽、CJK 字宽（`中文` 在 2× 下 30 px） |
| 解析与排版 | 启动自检 `VANTHEOR browser: pages=3 nodes=21 lines=75 links=2 anchors=2 glyphs=1125 missing=0 bold=35 italic=34 code=10 width=420 widest=408 parsed=0 layout=ok`：三页共 21 个块节点、75 个行段（强调变化处切分）、2 个链接、2 个可解析锚点，1125 个字符无一缺字形，粗/斜/代码三类强调分别覆盖 35/34/10 字节，最宽行 408 px 未超 420 px 栏宽（`parsed` 统计的是 `browse` 打开次数，自检用的是自己的副本） |
| 打开与导航 | `boot-browser` 输入 `browse` 后串口 `VANTHEOR browser: open page=about:home nodes=7 lines=29 links=2 link0=14,150,168,19`，终端回 `BROWSE PAGE=about:home NODES=7 LINES=29 LINKS=2`；`browse home` 以窗口实际宽度（490 px）排版 |
| 点击导航（真实按键） | 宿主先 `pointer_sweep` 把指针走到 link0 中心（不敲键盘，浏览器保持焦点与栈顶），再发 `mouse_button 1/0`：串口出现 `VANTHEOR input: button pressed=1 pointer=365,468 buttons=1` → `VANTHEOR browser: click page=about:security nodes=8 lines=22 links=0`，并且断言该按键行**先于**第一条 click 行，因此导航来自真实按键；随后 `browse click 98 159` 覆盖命令路径，串口 `VANTHEOR browser: click page=about:security ...`，终端回 `BROWSE CLICK PAGE=about:security NODES=8 LINES=… LINKS=0` |
| 前进/后退 | `browse back` → `BROWSE PAGE=about:home …`（历史栈回到上一页），`browse forward` → `BROWSE PAGE=about:security …`；空栈时 `browse back` 回 `BROWSE NO HISTORY`；浏览器窗口内 Backspace 走同一 `back()` 路径并打印 `VANTHEOR browser: key page=…` |
| 悬停 | `step_pointer` 把 QEMU 的 HMP `mouse_move` 按每包 ≤100 px 分步下发（大步会被截断），每批后输入 `uptime` 从会话摘要读回内核里的指针坐标，逐批收敛到 link0 中心；串口随即出现 `VANTHEOR browser: hover page=about:security link=0`，即真实 PS/2 移动事件命中了链接命中测试。`pointer_sweep` 是不敲键盘的版本，用于点击步骤 |
| 窗口标题跟随 | `boot-browser` 断言 `VANTHEOR wm: title kind=browser text="…" bytes=…` 的序列为 `VANTHEOR Home → Security model → VANTHEOR Home → Security model → VANTHEOR Home → Security model → VANTHEOR Home`（真实点击与命令交替驱动），并核对 `bytes` 等于文本长度 |
| 8042 字节分派 | `boot-interactive` 断言 `key_irqs`/`mouse_irqs` 真实增长（现在按字节计数）且指针坐标改变；`boot-browser` 的 `VANTHEOR input: button pressed=… buttons=…` 行证明按键位变化被解出并入队。历史上 IRQ1 误读鼠标字节会让包整体错位，修复后按钮事件稳定出现 |
| 地址栏 | 左侧显示当前地址（`#7ee787`），右侧显示文档 `<title>`（`text_dim`），只有两者不重叠时才画 |
| 滚动 | `browse down` 回 `BROWSE SCROLL=103`（视口 240 px 的四分之三，页面总高超出视口才滚动）；浏览器窗口的 PageUp/PageDown/Home/End 与 `browse up|down` 走同一 `page_scroll` |
| 错误地址 | `browse about:nowhere` → `BROWSE FAILED no such page`，窗口保持上一页而不是渲染空白 |
| 像素 | 宿主对 QEMU `screendump` 的页面区（`267,309,490,240`）逐像素统计：页背景 `#070b10` 占 88%，非背景像素 11128，标题绿 `#7ee787` 1152 像素——正文与标题确实被合成到屏幕上，而不是只有串口数字 |
| 焦点 | 打开浏览器会夺走键盘焦点，场景用一次 `Tab`（全局焦点循环）回到终端后再输入下一条；`browse down` 不重新聚焦，因此它之后不再发 `Tab`（多发一次会把焦点推到文件窗口，这也是最初超时的原因） |
| 边界 | 无 CSS/脚本/图片/表格/表单；无网络加载、缓存与历史持久化；单列流式排版；固定容量 64 节点/2 KiB 文本/24 链接/320 行段；`<title>` 既画在地址栏也写进窗口标题栏（`wm::set_title`）；中文受 408 字点阵表限制；窗口槽位从 6 增到 7，终端回复缓冲 48→64 字节；真实鼠标左键可注入（`mouse_button` 的包在修复 8042 来源分派后不再失步），拖拽/右键/滚轮未接线，点击证据同时来自真实按键与 `browse click`（与指针处理器同一个 `browser::click`），移动与悬停则是真 PS/2 事件 |
| 回归 | `boot-browser` 单场景 + 15 项宿主测试先通过，随后 `python tools\vantheor.py test --timeout 60` 全量 **35 条 PASS**（`selfhost` + 34 个 QEMU 场景） |

## 2026-12-09 后续迭代：SATA 端口中断与端口重扫

| 项目 | 证据与判定 |
| --- | --- |
| 路由 | `boot-ahci-irq` 串口 `VANTHEOR hw: ahci irq line=10 pin=1 gsi=10 vector=47 ports=6 status=ready`：`line/pin` 取自控制器配置空间 `0x3c`，GSI 10 经 MADT 的 ISA 覆盖映射到向量 47，6 个已实现端口全部写入 `PxIE=0x0040_0041`（DHRS+PCS+PRCS） |
| 全局中断门 | QEMU 的 `ahci_check_irq` 只有在 `GHC.IE`(bit 1) 置位时才 `qemu_irq_raise`；只置 `GHC.AE` 时读完一个扇区 `PxIS=0x1` 但 PCI 线不动、`irqs=0`，这是本次定位到的第一处控制器事实 |
| 端口中断源 | 端口初始化序列会写 `PxIE=0`，所以每次 `start_port` 在引擎运行后按已安装路由重新武装；不重新武装时第二次读仍 `pxie=0x0000`、中断不投递，这是第二处事实 |
| 中断投递 | 路由后的一次读令控制器在 D2H FIS 完成时自己置 DHRS：`VANTHEOR hw: ahci irq test vector=47 line=10 gsi=10 port=2 irqs=1 pxie=0x400041 is=0x4 pxis=0x1 events=0 status=ok`，`is=0x4` 是 `GHC.IS` 的端口 2 位，`pxis=0x1` 是处理者读到的 DHRS，说明中断经 I/O APIC → 向量 47 → 分发器到达 `ahci::on_irq` |
| 重扫 | 终端 `rescan` 打印 `VANTHEOR hw: ahci rescan ports=6 attached=1 irqs=1 is=0x4 pxis=0x1 events=0 changes=0`，回报 `RESCAN PORTS=6 ATTACHED=1 CHANGES=0`：6 个已实现端口里只有 `ide.2` 上的 SATA 盘在位（`attached=1`），拓扑与探测时一致所以 `changes=0` |
| 非 ATA 设备 | 不挂数据盘时该端口是 q35 默认的空 ATAPI CD：`VANTHEOR hw: ahci port port=2 det=3 sig=0xeb140101`，`attached` 计数把它算作在位但不出现在磁盘表里（`disks=0`），说明在位判定与 ATA 识别是两件事 |
| 边界 | QEMU 11 的 q35 IDE 总线拒绝热插拔（`device_add ide-hd,bus=ide.0` → `Error: Bus 'ide.0' does not support hotplugging`），其 AHCI 模型也从不置 `PxIS.PCS/PRCS`（源码里只有 TFES/SDBS/DHRS/OFS/HBFS/PSS 六个触发点），因此「设备真的被拔插」这一条在本 VM 内无法制造：中断投递、原因分类、`rescan` 的拓扑比较与重识别都是真的，缺的是实机热插拔事件；重扫只报告，不重挂卷（`persist` 持有启动时的盘引用），ATAPI/CD 不识别、无端口倍增器 |
| 回归 | `boot-ahci-irq` 单场景先通过（`line=10 gsi=10 port=2 irqs=1`），随后 `python tools\vantheor.py test --timeout 60` 全量 **34 条 PASS**（`selfhost` + 33 个 QEMU 场景），退出码 0 |

## 2026-12-09 后续迭代：HDA 播放通路

| 项目 | 证据与判定 |
| --- | --- |
| widget 图遍历 | `boot-hda` 读功能组的 subnode 表（`0x00020004` = 首节点 2、共 4 个），逐个查 `AUDIO_WIDGET_CAP` 得 NID 2 `0x0000001d`（类型 0 = 输出转换器）、3 `0x00400101`（类型 4 = 插孔）、4 `0x0010011b`（采集转换器）、5 `0x00400001`（输入插孔）；转换器没有连接列表参数（控制器应答 0），因此退回首个插孔 3，串口行 `stream dac=2 pin=3` 即这两个 NID |
| 转换器与插孔配置 | 对 NID 2 与 3 下发 `SET_STREAM_FORMAT`(0x200, payload `0x11`)、`SET_CHANNEL_STREAMID`(0x706, payload `0x10` = 标签 1/声道 0)，对插孔再下发 `SET_PIN_WIDGET_CONTROL`(0x707, `0x40`) 与 `SET_EAPD_BTLENABLE`(0x70c, `0x02`)；QEMU 的传输日志逐条对上 `nid 2 (dac), verb 0x200, payload 0x11` … `nid 3 (out), verb 0x70c, payload 0x2` |
| 流描述符位置 | 输出流描述符从 `0x80 + 4*0x20 = 0x100` 起（描述符窗口 0~3 是输入流、4~7 是输出流）；QEMU 日志 `st #4: start 1 (ring buf 16000 bytes)` 说明启动的是第 4 号（首个输出）流与标签 1 |
| 命令/应答环宽度 | `CORBSIZE` 可读（`0x42`，当前 8 项）不可写，而引擎按 256 项回绕；按回读值取模时第 9 条命令落在引擎没读的槽位，QEMU 日志连续出现 `verb 0x00000000` / `not handled: nid 0 (root), verb 0x0`，内核侧每条 verb 都超时。改为固定 256 项取模后 9 条命令全部命中 `nid 2/3/4/5` |
| 缓冲描述符表 | 4000 帧方波写成两项各 8000 字节、`align(128)` 的描述符，flags=1（IOC）；QEMU 日志 `bdl/0: 0x… +0x1f40, 0x1`、`bdl/1: 0x… +0x1f40, 0x1` 与串口 `bytes=16000` 一致 |
| 完成判据 | 轮询 `SDnSTS`：`status=0x24` = bit2 缓冲完成（`BCIS`）+ bit5 FIFO 就绪；`lpib=8192` 是观察到完成时的位置（该引擎在 BDL 末尾把 LPIB 回绕到 0，所以不能用「LPIB 等于长度」当判据），TSC 计时约 6.3 亿周期，接近 8000 字节 / 48 kHz 的真实时长 |
| 宿主侧样本 | `-audiodev wav,path=audio.wav` 落盘的 `build/boot-hda.wav` 被 `hda_test` 解析：峰值 8000（等于方波幅度）、2026 个 16-bit 立体声样本、20 次过零；断言峰值 ≥1000、过零 ≥8，静音或噪声都会失败，PASS 行打印 `dac=2 pin=3 peak=8000 samples=2026 transitions=20` |
| 边界 | 单流单标签、轮询无流中断；未下发音量/静音 verb（本机转换器复位即满幅不静音），因此没有音量控制证据；HDA 侧仍无采集样本；`SDnSTS` 只处理完成位，FIFO/描述符错误位未分类上报 |
| 回归 | `boot-hda` 单场景先通过（`wav=build/boot-hda.wav`），随后 `python tools\vantheor.py test --timeout 60` 全量 **33 条 PASS**（`selfhost` + 32 个 QEMU 场景），退出码 0；`boot-audio` 的 AC'97 断言不受影响 |

## 2026-12-09 后续迭代：审计账本的退出落盘、签名与滚动保留

| 项目 | 证据与判定 |
| --- | --- |
| 退出路径自动落盘 | `boot-audit` 全程没有键入 `audit save`，只键入 `reboot` 两次与 `shutdown` 一次；串口依次出现 `VANTHEOR audit: persistence reason=reboot records=64 digest=<D1> signature=ok rotated=no status=ok`、`reason=reboot … digest=<D2> … rotated=yes`、`reason=shutdown … rotated=yes`。`audit_test` 断言三条 `reason` 依次为 `reboot,reboot,shutdown`、`rotated` 依次为 `no,yes,yes`、每条 `records>=5` 且 `signature=ok` |
| 发行密钥签名与恢复校验 | 同一场景第二次启动打印 `VANTHEOR audit: restore records=64 digest=<D1> signature=ok status=ok`，第三次启动打印 `restore records=64 digest=<D2> … status=ok`：恢复走 `fs::read_signed_file`（CRC + Ed25519 按路径签名）后才解析记录，所以签名、路径、内容三者任一不符就不会有 `status=ok`。测试逐字比对 `<D1>`/`<D2>` 与落盘摘要，并断言日志里没有 `status=corrupt` |
| 滚动保留一代 | 第三次启动另有 `VANTHEOR audit: restore previous records=64 digest=<D1> signature=ok status=ok`：`/boot/audit.1.log` 是第二次落盘时对第一次快照重新签名的副本，摘要与被替代的那份逐字相同；第一次落盘时打印 `rotated=no`（此前没有快照可滚），且测试要求 `restore previous` 恰好出现一次 |
| 无卷时降级 | `boot-power-cycle` 不挂数据盘，`reboot` 打印 `VANTHEOR audit: persistence reason=reboot records=64 status=skipped detail=no-volume` 后照常重启（两次 loader 行、S3 往返、唤醒后 `echo resumed` 全部保持）；`boot-release` 等无盘场景只打印 `restore records=0 status=absent`，不产生 `failed` 事件 |
| 关机出口 | `shutdown` 命令先落盘再调 `power::power_off()`，串口出现 `VANTHEOR power: shutdown s5 control=0x… target=0x…`，QEMU 以状态 0 退出（`audit_test` 用 `process.wait` 断言退出码）；`reboot` 的出口仍是 FADT 复位寄存器，`boot-power-cycle` 的 `reboot source=acpi` 断言不变 |
| 边界 | 开发签名种子随镜像进入内核，因此只证明「卷上账本与该内核写出的一致、未被第三方改过」，不证明内核自身没作弊；只有一代滚动（`/boot/audit.1.log`），没有多代轮转、压缩与异地转发；快照仍只有 64 条环形缓冲；电源键触发的 S5（SCI 上下文）与 `qemu-test-exit` 停驻路径都不落盘；`/boot/audit.sha256` 是旧格式残留文件，不再参与校验 |
| 回归 | `python tools\vantheor.py test --timeout 60` 全量 **33 条 PASS**（`selfhost` + 32 个 QEMU 场景函数），退出码 0；受影响场景单独重跑先各自 PASS（`boot-audit`、`boot-power-cycle`），宿主单测全部 `test result: ok` |

## 2026-12-09 后续迭代：用户进程的调度权重

| 项目 | 证据与判定 |
| --- | --- |
| 权重决定派发顺序 | `boot-shell` 输入 `nice`（同一 echo 镜像，权重 0 的先入队、权重 3 的后入队），回复 `NICE LOW=1 HIGH=2`；串口随后先出现 `VANTHEOR proc: start pid=2 name=nice-high root=0x1bd000`、再出现 `start pid=1 name=nice-low root=0x1b5000`。`shell_test` 解析回复里的两个 pid，按 `start` 行在日志中的位置断言高权重先跑，PASS 行打印 `nice=high-first(2 before 1)` |
| `SYS_SET_NICE` 与继承 | 同一场景的 `VANTHEOR proc: nice pid=2 old=3 new=1`：进程从入队权重 3 起跑，说明 `spawn_with_nice` 写入的权重被进程读到；`boot-procs` 的 `VANTHEOR proc: nice pid=2 old=0 new=1` 是普通 echo 的路径；`boot-forks` 的 `VANTHEOR proc: fork parent=1 child=2 root=0x1bd000 nice=0 inherited=yes` 证明 `fork` 复制权重 |
| 默认不回归 | 全 0 权重时 `dispatch` 仍按游标轮转，`boot-procs` 的 `starts[0]=worker`、`starts[1]=echo` 与「echo 在 worker 睡前退出」两条并发断言不变；`boot-forks` 的 fork 正则改为接受 `nice=`/`inherited=` 两个新字段 |
| 边界 | 权重是静态整数（0–9），无老化/动态调整；无权限检查，进程可自抬权重（不是安全边界）；只作用于用户进程队列，与内核线程优先级/时间片是两套策略；用户进程仍只在 BSP 上被抢占 |
| 回归 | `python tools\vantheor.py test --timeout 60` 全量 **33 条 PASS**（`selfhost` + 32 个 QEMU 场景函数），退出码 0；宿主单测全部 `test result: ok`（`vantheor-runqueue` 21 项） |

## 2026-12-09 后续迭代：同级线程的调度时间片

| 项目 | 证据与判定 |
| --- | --- |
| 时间片策略（宿主） | `vantheor-runqueue` 21 项全过，新增 6 项：`a_slice_holds_the_thread_until_its_quantum_is_spent`（片 2 时第一次派发 `Keep`、第二次 `Switch`，被切进来的线程 `used=0`）、`a_switched_in_thread_starts_a_fresh_slice`（3 次派发的片连续 `Keep` 两次后轮转，回到被切走的线程时 `used` 已归零）、`a_higher_priority_preemption_restarts_the_lower_slice`（高优先级退休后低优先级重新获得完整一片）、`a_zero_quantum_keeps_the_dispatch_per_tick_rotation`（`DEFAULT_QUANTUM=0` 时每次派发都轮转）、`quantum_accessors_reject_unknown_threads`、`waiting_with_priority_counts_only_that_level` |
| 启动证据 | `boot-release` 串口 `VANTHEOR sched: quantum slice=2 threads=2 turns=3,3 keeps=4 rotations=4`：两个同优先级（3）线程各带 2 次派发的时间片，都被切换进 3 次；`keeps=4` 是片内保持的次数，`rotations=4` 是片用尽后轮转的次数，两者相等说明每次轮转前都真的用完了一片；该行已进 `BOOT_TAIL`，所有 QEMU 场景逐条断言 |
| 多核一致 | `boot-smp`（`-smp 4`）输出同一条 `VANTHEOR sched: quantum slice=2 threads=2 turns=3,3 keeps=4 rotations=4`，说明自检线程固定在 BSP 上时计数与单核逐字相同，没有被 AP 的派发干扰 |
| 线程计数不变 | `scheduler ready threads=6` 与 `scheduler: kernel threads=6` 保持原值：四个自检线程（优先级 1/2/3 各一对）都在该行打印之后入队，并在报告前 `retire`，就绪数回到 6 |
| 边界 | 时间片是静态值、无动态调整与老化，`used` 为 8 位；用户进程仍走 `proc::preempt`，不读该 `quantum`，因此没有用户态 `nice`；片内不切换意味着同级线程最长一片内拿不到 CPU |

## 2026-12-09 后续迭代：静态优先级调度与审计日志持久化

| 项目 | 证据与判定 |
| --- | --- |
| 优先级策略（宿主） | `vantheor-runqueue` 15 项全过，新增 5 项：`a_higher_priority_thread_preempts_the_round_robin`（优先级 3 先于 1 被派发，且高优先级未退休前低优先级始终 `Keep`）、`a_lower_priority_thread_runs_once_the_higher_one_retires`（退休高优先级后低优先级才 `Switch`，重复退休返回 `UnknownThread`）、`a_priority_level_shares_the_cpu_round_robin`（两个同级线程交替、低级别一次都不运行）、`stealing_takes_the_highest_priority_migratable_thread`（两个等待线程中偷走优先级 4，留下优先级 1）、`retiring_frees_a_slot_for_a_new_priority`（槽位复用并接受新优先级） |
| 启动证据 | `boot-release` 串口 `VANTHEOR sched: priority high=2 low=1 first=high high_at=1 low_at=2 ran=2`：启动线程优先级 0，自检线程低 1、高 2，二者各记录首次运行的序号后退休；该行已进 `BOOT_TAIL`，所有 QEMU 场景逐条断言；两次独立运行顺序一致 |
| 调度计数 | 同一次启动的 `VANTHEOR sched: queues cpus=1 dispatched=0:315 migrated=0 steals=0 pinned=2`：启动线程仍在派发、两个自检线程按设计不迁移（`pinned=2`），单处理器下没有迁移与窃取 |
| 边界 | 优先级静态，无继承/捐赠/老化、无时间片配额、无实时期限调度与用户进程优先级；`retire` 是线程自行退出而非内核回收栈，两个自检栈各 8 KiB 按线程生命周期存在；窃取先比优先级再比队列长度，可能让长队列的紧急线程先走而饿死同核低优先级线程 |
| 审计快照与校验（宿主） | `audit::snapshot` 用与哈希链相同的 `seq\|kind\|subject\|object\|status\|tick` 记录序列化保留事件；`verify_snapshot` 先比 SHA-256，再逐条检查六个字段、kind/status 白名单与十进制序号/tick，截断或改写的记录即使重算摘要也会被形状检查拒绝。编译期无宿主单测（该模块依赖内核串口与锁），由启动场景覆盖 |
| 审计跨启动证据 | `boot-audit-1` 首次启动打印 `VANTHEOR audit: restore records=0 status=absent reason=not-found`，执行 `audit save` 后打印 `VANTHEOR audit: persistence records=64 bytes=2051 digest=39efde3aeb05dc736df4512c0dadf63cf2b12c9ecff8c0112ca7c93ee1654950 status=ok`；同一 `audit-data.img` 第二次启动打印 `VANTHEOR audit: restore records=64 digest=39efde3aeb05dc736df4512c0dadf63cf2b12c9ecff8c0112ca7c93ee1654950 status=ok`，与首次写入逐字节相同，且没有 `corrupt` 行；restore 行已进 `BOOT_TAIL` |
| 审计边界 | 快照只含当前保留的 64 条（更早的已被环形覆盖），恢复是校验与计数、不回放进内存环；摘要与日志同处可写卷，证明完整性但不证明来源真实性；写入由终端命令触发而非关机自动落盘，无轮转文件与远程汇聚（第 41 项已改为 `reboot`/`shutdown` 退出路径自动落盘、发行密钥签名与一代滚动，本节保留当时的记录） |
| 回归 | `python tools\vantheor.py test --timeout 60` 全量 **33 条 PASS**（`selfhost` + 32 个 QEMU 场景函数，含新增 `boot-audit`），退出码 0；宿主单测全部 `test result: ok`（`vantheor-runqueue` 15 项）。首轮在 `boot-power-cycle` 因宿主 `sendkey` 丢字母（`command="echo resued"`）超时，单场景重跑 PASS；失败点之后的 GPU/virgl/音频/HDA/驱动/SMP/安装器/安装介质/OTA/审计 10 个场景补跑全部 PASS |

## 2026-12-09 后续迭代：差分补丁、DNS 解析与能力令牌

| 项目 | 证据与判定 |
| --- | --- |
| 差分补丁编码/应用（宿主） | `vantheor-otadiff` 11 项：相同缓冲 → 1 条 `COPY` 复制全部字节；改 1 字节 → 2 条 `COPY` + 1 条 `INSERT`（复制 63 B、插入 1 B）；4 KiB 镜像改两处 → 复制 ≥4000 B、字面量 ≤8 B、补丁字节数 < 目标 1/8；空目标 → 0 条指令且写回 0 字节 |
| 差分补丁拒绝路径 | 截断指令流 `Truncated`、未知操作码 `Opcode`、越界 `COPY` `OutOfRange`、伪造摘要 `Digest`、输出缓冲过小 `Length`、`ops`/`literals` 耗尽分别 `OpSpace`/`LiteralSpace` |
| 差分补丁启动证据 | `boot-release` 串口 `VANTHEOR ota: delta base=3072 target=3136 ops=8 copies=4 inserts=4 copied=3058 inserted=78 patch_bytes=134 verified=1`：3 KiB 合成镜像改三处并追加 64 B 后编码/应用/验摘要，补丁 134 B；该行已进 `BOOT_TAIL`，所有 QEMU 场景逐条断言；审计账本记 `kind=persist subject=ota object=delta-patch status=ok` |
| DNS 编解码（宿主） | `vantheor-dns` 9 项：查询逐字节等于 RFC 布局（29 B）、末尾点等价、五类非法名称（空名/空标签/超长标签/非法字符/超长名）、小缓冲、单 A 应答、CNAME+AAAA 跳过、NXDOMAIN 空应答、id 不匹配与非应答拒绝、字段截断 `Truncated` 与记录越界 `BadRecord` |
| DNS 启动证据 | `boot-net` 的 `VANTHEOR net: dns selftest name="example.com" query_bytes=29 reply_bytes=45 answers=1 address=93.184.216.34 rcode=0 status=ok`（用编码出的查询自拼应答再解析）与 `VANTHEOR net: dns query name="example.com" server=10.0.2.3 id=0x5644 attempts=1 answers=2 address=172.66.147.243 status=ok`（slirp 转发给宿主解析器后拿回的真实应答，两个 A 记录）；两条行都由 `boot-net` 断言 |
| DNS 不谎报 | 无应答打印 `status=unavailable reason=no-response`；有应答但无 A 记录打印 `answers=0 rcode=<n> status=unavailable reason=empty`；两种情况都不打印地址，也不声明解析成功 |
| 能力令牌（宿主） | `vantheor-cap` 10 项：授予/校验、缺权 `Denied`、非法权限 `BadRights`、伪造代次 `Revoked`、伪造槽位 `Unknown`、撤销后复核 `Revoked`、槽位复用后旧令牌仍 `Revoked`、子集派生、越权 `Escalation`、按端点撤销计数、表满 `Exhausted` 与回收 |
| 能力令牌启动证据 | `boot-release` 串口 `VANTHEOR ipc: capability channel=1 message=16 grants=3 live=0 revoked=3 denied=5 verified=1`：写令牌放行发送 16 B、读令牌收下同一批字节、读令牌授权写被拒、按端点撤销后旧令牌失效；该行已进 `BOOT_TAIL` |
| 边界 | 令牌不能跨进程传递（仅进程内整数令牌，无 `SYS_CAP_*`）；DNS 只有 UDP 明文 A 记录（无 EDNS/AAAA/PTR/缓存/DoT）；差分补丁只在内存里验证，不落盘、不随更新包传输、不参与签名 |
| 回归 | `python tools\vantheor.py test --timeout 60` 为 **32 条 PASS**（`selfhost` 固定点 + 31 个 QEMU 场景），退出码 0、无 `ValueError`/超时；宿主单测新增 `vantheor-otadiff` 11 项、`vantheor-dns` 9 项、`vantheor-cap` 10 项，其余 crate 仍为 `test result: ok`。`boot-net` 在单独调试时曾因宿主侧主动连接监听线程 30 秒内没收到请求而超时，原样重跑 `net_test` 通过（DNS 两条新行与既有 TCP/TLS/pcap 断言全部命中），随后全量回归一次通过 |

## 2026-12-09 爻言值运行时、Linux 静态启动路径与可切换主题

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 值运行时宿主测试（`vantheor-yaoyan`，72 项） | 新增 10 个「执行机器码 ↔ 字节码 VM」逐条比对的用例：`native_value_image_prints_text_and_converts`（`言`/`转文`）、`builds_and_joins_lists`（清单构造/取值/改存/连串）、`reads_record_fields`（物取字段与相等）、`carries_errors_through_tasks`（错误值跨做法）、`catches_failures_with_an_attempt`（`试` 捕获除零）、`bubbles_failures_out_of_tasks`（跨做法冒泡）、`matches_text_builtins`（文本内建）、`keeps_three_valued_logic`、`compares_text_by_content`、`records_uncaught_failures`；`machine_backend_lowers_value_programs_to_runtime_calls` 断言值程序被降级而不是被拒绝。全量 `test result: ok. 72 passed; 0 failed` |
| 值表示与 ABI | 整数为裸 i64；非整数为 `OBJECT_TAG \| index`（`0x7FFE_0000_0000_0000`，高 16 位判对象，低 48 位为句柄下标），`RuntimeAbi` 为 `#[repr(C)]`（`runtime` 指针 +0、常量表 +8、`unit` +16、`unsure` +24、35 个 `extern "sysv64"` 槽位 +32 起），`Image::bind_runtime` 在装载期回填；错误文案与字节码 VM 逐字一致（`加 不能组合 X 与 Y`、`除零`、`整数溢出`、`` `点` 没有字段 `横` ``） |
| ELF 边界如实拒绝 | `yaoc 原生` 对需要运行时的程序报错并给出调用点与常量数（`Image::needs_runtime()`），纯整型 `lang/examples/原生.爻文` 仍生成 `build/yaoyan-native.爻像`（字节=4959 机器码=854 全局=4）并由 `boot-yaoyan-native` 直接执行 |
| Linux 入口栈与 auxv | `boot-release` 串口 `VANTHEOR linux: auxv entries=12 phdr=0x800001fe00 stack=0x800001fef0`：12 对键值（`AT_PAGESZ`/`AT_PHDR`/`AT_PHENT`/`AT_PHNUM`/`AT_ENTRY`/`AT_UID`/`AT_EUID`/`AT_GID`/`AT_EGID`/`AT_SECURE`/`AT_RANDOM`/`AT_EXECFN`）+ `AT_NULL`；`AT_PHDR` 指向栈上程序头副本，用户态读回 `p_type == 1` |
| 启动期信号、unmap 与 readlink | `VANTHEOR linux: startup signals=3 munmap_pages=1 exec_path=5`：`rt_sigaction` 与 `rt_sigprocmask` 各返回 0、`munmap` 清掉 1 页后重新映射成功、`readlink("/proc/self/exe")` 得到 `/init`（5 字节） |
| 系统调用总数 | `VANTHEOR linux: compat verified syscalls=23 exit=0 mmap=0x8000040000 brk=0x8000102000 tid_cleared=1 random=16`：冒烟程序共 23 次调用，覆盖 18 个调用号（原 14 个 + `munmap`/`rt_sigaction`/`rt_sigprocmask`/`readlink`，`SYS_EXIT` 与 `SYS_EXIT_GROUP` 共用一个分支），状态 0 退出 |
| 美观自检 | `VANTHEOR gfx: theme dark=0xfb5d679cae854a25 light=0x35ecc19ef373a825 scale=1 hidpi=2 motion=0/50/100 ok=1`：暗/亮主题各画 16×16 瓦片并从 MMIO 读回算 FNV 校验和，HiDPI 前缀宽度翻倍、动画从 0 到 100（200 ms）在 0/100/200 ms 的三次采样为 0/50/100 |
| 主题运行时切换（`boot-shell`） | 同一会话里键入两次 `theme`：`VANTHEOR session: command="theme" reply="THEME LIGHT" commands=30 events=81 frames=132 ... theme=LIGHT` → `command="theme" reply="THEME DARK" commands=31 events=87 frames=143 ... theme=DARK`。回复来自 `gfx::toggle_theme()` 的返回值，行尾 `theme=` 来自合成器自己的 `gfx::theme_name()`，`frames` 从 132 涨到 143 说明两次切换都真的重绘；`tools/vantheor.py` 断言序列必须恰好是「亮 → 暗」，只翻一次或翻不回去都失败 |
| 配色对比度审计（`vantheor-theme`，5 项） | `contrast_extremes_match_the_wcag_formula`（黑白 21.0、同色 1.0、参数对称）、`body_text_meets_aa_on_every_surface`（两套方案的 `text` 在 `window_bg`/`pane_bg`/`terminal_bg`/`editor_bg`/`sidebar`/`panel`/`dock`/`title_bg` 上全部 ≥4.5:1）、`secondary_text_and_status_green_stay_readable`（`text_dim` 八个表面 ≥4.5:1，`text_green` 五个表面 ≥4.5:1）、`syntax_roles_stay_readable_on_the_editor_body`（7 个语法色 ≥4.5:1，行号 ≥2.0:1）、`the_two_schemes_are_complete_and_actually_differ`（暗色 `window_bg` 亮度更低、26 个角色逐一不同）；全量 `test result: ok. 5 passed` |
| 设置窗口主题切换（`boot-release`） | 启动自检点开 Dock 的 Settings 后按 `T`（扫描码 0x14）两次，串口输出 `VANTHEOR apps: theme switch light=1 dark=1 repaint=1`：第一次按 `T` 后 `gfx::theme_name()` 为 `LIGHT` 且 Dock 背景像素与切换前不同，第二次按 `T` 后回到 `DARK` 且像素与切换前逐值相等；面板最后一行显示 `THEME DARK`/`THEME LIGHT`。该行前缀已进 `BOOT_TAIL`，31 个 QEMU 场景都会断言 |
| 主题拼写解析（`vantheor-shellcmd`，9 项） | `native_theme_spellings_reach_the_theme_command`：`theme`、`主题`、`:ti` 三条都规范化为 `theme`；`the_table_has_no_duplicate_spellings` 同时覆盖新增三条，全量 `test result: ok. 9 passed` |
| 暗色取值不变 | `Palette::DARK` 的 26 个角色与原 11 个颜色常量 + 3 个应用底色 + 9 个编辑器语法色逐字节相同，默认启动帧与切换前的合成结果一致（`boot-release` 的 `VANTHEOR desktop: frame ready checksum=` 等既有断言照旧通过） |
| 每条断言进 `BOOT_TAIL` | `VANTHEOR linux: auxv entries=`、`VANTHEOR linux: startup signals=`、`VANTHEOR gfx: theme dark=` 三条前缀进入 `BOOT_TAIL`，31 个 QEMU 场景逐条断言 |
| 回归覆盖 | QEMU 场景数不变（34），`selfhost` 固定点成立；全量 `python tools\vantheor.py test --timeout 60` 为 **35 条 PASS**，宿主单测另计且全部 `test result: ok`，无 `ValueError`/超时 |
| 明确未做 | ELF 映像不携带值运行时（需要运行时即拒绝）；句柄只有 48 位下标，极端大整数与 `0x7FFE` 前缀重合时按 Int 回退；外部 musl/glibc 静态二进制因离线工具链没有 linux 目标仍未实测；`munmap` 只解除用户窗口内的匿名私有页，文件映射不存在；`rt_sigaction`/`rt_sigprocmask` 是 no-op 语义但**没有信号投递**；QEMU 为 1×（`scale=1`），主题切换是下一帧直接换色（无过渡动画），亮色取值由 `vantheor-theme` 的对比度测试守住但没有色盲模拟与逐像素无障碍审核，桌面合成动效与全量 DPI 排版未接管 |

## 2026-12-09 TLS 1.3 客户端与自研工具链

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| TLS 向量（`vantheor-tls`，共 14 项） | X25519 两组 RFC 7748 向量、HMAC-SHA256 两组 RFC 4231 用例、HKDF RFC 5869 case 1、ChaCha20-Poly1305 RFC 8439 §2.8.2 的密文与标签、AEAD 篡改拒绝、`record_nonce` 的序列号异或位置、`HKDF-Expand-Label` 的长度编码、ClientHello 的套件/组/版本/SNI 字段、ServerHello 拒绝外来套件与缺失 `supported_versions` |
| X.509 解析与路径校验（`vantheor-x509`，15 项） | 固定 DER 证书夹具（`crates/x509/src/fixtures.rs`，由 `cryptography` 生成的 Ed25519 CA 与叶证书十六进制）覆盖：CA 字段（`is_ca`/`pathLength=1`/Ed25519 公钥/有效期 `2020-01-01..2035-01-01`）、叶证书 SAN、两级链通过、锚点直签叶通过、主机名不符、过期、未知根、外来 CA 签发、ECDSA 叶密钥被拒、篡改签名、截断 DER、通配符只匹配一层、未知时钟跳过窗口、超长链、拼接解析 |
| TLS 与 OpenSSL 互操作 | `handshake_against_a_real_tls13_server` 现场启动 `tools/tls_server.py`（OpenSSL 3.5.7、Ed25519 叶证书 + 开发 CA 链、`minimum_version=TLSv1.3`），断言握手摘要 `cipher=0x1303 group=0x001d`、`peer_verified=true`、`chain_depth=2`、`certificate_bytes>200`、服务端打印 `CIPHER=TLS_CHACHA20_POLY1305_SHA256 VERSION=TLSv1.3`、服务端解出的明文请求为 `GET / HTTP/1.0\r\n\r\n`、客户端解出的响应以 `HTTP/1.0 200 OK` 开头 |
| TLS 认证失败即断 | `handshake_refuses_an_untrusted_chain`（锚点换成无关公钥）得到 `bad-peer-certificate` 且 `certificate_error()=untrusted-root`；`handshake_refuses_a_foreign_host_name`（请求 `example.invalid`）得到 `host-mismatch`。两者都不产生 `Summary`，即没有任何应用数据被发送 |
| 内核内 TLS 端到端 | `boot-net` 串口 `VANTHEOR tls: connect target=10.0.2.2:4443 local_port=45001 status=ok` → `VANTHEOR tls: handshake cipher=0x1303 group=x25519 key_share=32 server_finished=1 client_finished=1 records=6 handshake_bytes=1050 random=csprng server_auth=chain peer_verified=1 chain_depth=2 cert_bytes=613 anchors=1 anchor=dev-ca clock=cmos now=1796814684 status=ok` → `VANTHEOR tls: request bytes=40 sent=yes` → `VANTHEOR tls: response bytes=51 text="HTTP/1.0 200 OK..Content-Length: 12....VANTHEOR-TLS" status=ok` → `VANTHEOR tls: close sent=yes acknowledged=1`：链验签、握手签名、请求、解密后的响应与关闭都在真实 e1000 + slirp 路径上完成 |
| 内核熵池（`vantheor-entropy`，8 项宿主测试 + 启动断言） | 宿主侧固定「同种子同流、不同种子不同流、连续 `fill` 不同、吸收后再取不同、非对齐长度、未播种仍出字节且 `seeded()=false`、`fill` 后 fingerprint 变化、同一次 `fill` 的各 32 字节块互不相同」。启动侧所有场景的 `BOOT_TAIL` 要求 `VANTHEOR entropy: sources=… absorbed=… fingerprint=…` 出现在时钟行之后、`hw: pci devices=` 之前（池在设备初始化前播种）；`boot-net` 进一步断言 `sources=rdrand,tsc,clock,stack`、`rdrand=4`、`absorbed=4`、`output=32`、`health=ok`，并要求 TLS 行 `random=csprng`。CPU 没有 RDRAND 时 `kernel/src/hw/rdrand.rs` 由 CPUID 门控直接返回 `None`（否则 `#UD`，见「明确未做」里的历史故障），启动行改印 `sources=tsc,clock,stack`。同一镜像三次启动的 fingerprint 各不相同（`dd3ac2f9`/`47864bf9`/`45374e8a`），说明池不是确定性常量 |
| CMOS 时钟 | 所有启动场景断言 `BOOT_TAIL` 里的 `VANTHEOR clock: source=cmos utc=2026-12-09T10:00:08 unix=1796810408 binary=0 hour24=1 valid=1`；`boot-net` 另外要求 `now` 落在 2020–2100 年之间，并使用它作为证书有效期的时间基准 |
| 对端自己的证据 | 同一场景里 `tools/tls_server.py` 打印 `CIPHER=TLS_CHACHA20_POLY1305_SHA256 VERSION=TLSv1.3`，并把解出的明文请求写到 `build/boot-net.tls-request.bin`；测试逐字节比对 `GET / HTTP/1.0\r\nHost: vantheor.local\r\n\r\n`，缺任何一项即失败。因此不是「串口自称成功」 |
| 汇编器（`vantheor-vasm`，13 项） | 逐字节比对的编码用例（`mov`/`add`/`sub`/`cmp` 的 REX.W+ModRM、`[rbp-8]` 的 SIB+disp32、`movzx` 的 `[base+index]`）、字符串转义、注释与空行、前向标签的 `call` 位移、重复/未定义标签、缺入口、`.rodata`/`.data` 各自成页且 `.quad` 回填绝对地址、ELF 头三段 `PT_LOAD`（空段不写程序头） |
| C 子集编译器（`vantheor-vacc`，12 项） | 帧布局与 `sub rsp` 对齐、参数从 `rdi`/`rsi` 落栈、`while`/`if` 的 `$top`/`$else` 标签、`&&`/`||` 各自的 `$false`/`$true` 短路标签、`idiv` 商与余数、`write`/`exit` 内建成 `int 0x40`、字符串字面量在 `.rodata` 去重、原型无参数名、未知变量与缺 `;` 的行号、参数超过 6 个被拒、编译产物是合法 ELF |
| 工具链端到端 | `boot-toolchain` 串口 `VANTHEOR toolchain: image bytes=12288 measured=12288 functions=2 strings=2 entry=main compiler=vacc assembler=vasm linker=vld`、`queued pid=1 name=c-demo`、`proc: start pid=1 name=c-demo`、程序自身输出 `VANTHEOR toolchain: hello from C` 与 `VANTHEOR toolchain: loop sum=55`、`proc: exit pid=1 status=0 reaped=0 spawned=1 exits=1`、`reclaim pid=1 frames=8`：C 源码由仓库内编译器生成机器码，被调度器执行并经 `int 0x40` 输出 |
| 构建期无外部工具链 | `kernel/build.rs` 只调用 `vantheor_vacc::translate` 与 `vantheor_vasm::compile`，不启动系统 C 编译器/汇编器/链接器；新增 crate 后先不带 `--locked` 构建一次更新 `Cargo.lock`，随后 `--locked` 构建通过 |
| 回归覆盖 | QEMU 场景 30 → 31（新增 `boot-toolchain`）；`host_tests` 增加 `-p vantheor-hal`。全量 `python tools\vantheor.py test --timeout 60` 为 **32 条 PASS**（`selfhost` 固定点 + 31 个 QEMU 场景），宿主单测另计且全部 `test result: ok`，无 `ValueError`/超时 |
| 明确未做 | TLS 只认 **Ed25519** 证书链（RSA/ECDSA 链明确拒绝，日志 `unsupported-signature`/`unsupported-key`）；无 CRL/OCSP/name constraints/吊销；只有客户端、只有 TLS 1.3、只有 `x25519` + `ChaCha20-Poly1305`，无会话恢复/0-RTT/ALPN/客户端证书，ClientHello 随机数来自内核熵池（SHA-256 计数器模式、非标准 DRBG、只在启动吸收一次），阻塞式连接无重传超时与拥塞控制；时钟只有启动一次 CMOS 读数、无 NTP 校正；CA 与签发种子仍是仓库内开发密钥（无 HSM、无轮换）。工具链无预处理器、无全局变量/`.bss`、无 `struct`/`union`/`enum`/`typedef`、无 `for`/`switch`/`break`/`continue`、无函数指针与变参、无浮点与 SSE、无优化器、无调试信息、无共享库/动态链接 |

## 2026-12-09 IPv6 控制面、拼音输入法、架构 HAL 边界

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| IPv6 地址与前缀 | `boot-net` 串口 `VANTHEOR net: ipv6 link-local fe80::5054:ff:fe12:3456 eui64=5054:00ff:fe12:3456 type=link-local`，随后 `VANTHEOR net: ipv6 router advertisement status=unavailable fallback=static-prefix` 与 `VANTHEOR net: ipv6 global fec0::5054:ff:fe12:3456 prefix=fec0::/64 source=static status=ok`：slirp 不回应 RS，日志如实写回退而不是假称收到通告 |
| 帧级解析自检 | `VANTHEOR net: ipv6 selftest checks=5/5 header=1 ra=1 na=1 icmp-checksum=1 udp-checksum=1`：内存构造的报文验证 IPv6 头往返、Router Advertisement（前缀/MTU/路由器 MAC）、Neighbor Advertisement 与 ICMPv6/UDP 两种伪首部校验和 |
| NDP 与对端握手 | `VANTHEOR net: ipv6 ndp target=fec0::2 status=unavailable reason=e1000 received no neighbour advertisement next_hop=arp-hint`（solicited-node 组播与 ARP 提示两次尝试都不答），随后 `VANTHEOR net: ipv6 summary link_local=1 global=1 solicitations_answered=3 ndp_entries=0 tx_total=..`：对端为本机地址连发 3 次 NS，本机逐个回 NA |
| 抓包证明两个方向 | `boot-net` 的 QEMU 命令行加 `-object filter-dump,id=netdump,netdev=n0,file=../boot-net.pcap`，测试解析 `build/boot-net.pcap` 并断言：本机 MAC 发出的 ICMPv6 135（NS）≥1、136（NA）≥1，且存在非本机 MAC 的 IPv6 帧；缺任何一项即失败 |
| IPv6 数据面边界 | `VANTHEOR net: icmpv6 echo source=fec0::5054:ff:fe12:3456 target=fec0::2 reply=absent reason=e1000 received no ICMPv6 echo reply` 与 `VANTHEOR net: udp6 echo source=... target=fec0::2:2325 status=unavailable reason=e1000 received no IPv6 UDP reply`：slirp 在应答 NS 后仍不回送数据，因此没有端到端数据证据，测试只断言这些行的存在，不把它算成成功 |
| 输入法宿主测试（`vantheor-ime`，20 项） | 前缀匹配与表顺序、跨 2 页翻页与边界夹紧、第 2 页数字选字、空格/回车提交、Esc 取消、退格与空组字退格、空闲非字母键 `Pass`、`COMPOSITION_MAX` 溢出、非小写字节、`reset`、空表全流程、全键遍历总计性 |
| 字典生成 | `python tools/gen_pinyin.py` 从 408 个点阵字生成 389 条 `(音节, 码点)`；19 个缺读音的都是标点/符号；两次运行输出字节一致（生成文件无时间戳、LF 换行） |
| 拼音→汉字→命令端到端 | `boot-ime`：QEMU monitor 发 `ctrl-spc`、`lie`、`1`、回车、`ctrl-spc`，串口出现 `VANTHEOR ime: active=1 text="lie" candidates=1 page=1/1 first=列 toggles=1 commits=0`、`VANTHEOR ime: active=1 text="" candidates=0 ... commits=1`、`VANTHEOR ime: active=0 toggles=2 commits=1`，随后 `VANTHEOR session: command="列" reply="etc/ readme.txt apps/ home/ "` |
| HAL 宿主测试（`vantheor-hal`，6 项） | 只有 x86_64 的 `implemented()` 为真、三个目标名稳定、`Stub` 的页大小/CPU 标识/端口能力、tick 推进与饱和、中断状态默认关闭、`Default` 等价于 `new` |
| HAL 接线证据 | 每个 QEMU 场景都断言 `VANTHEOR arch: hal target=x86_64`（已进 `BOOT_PREFIX`）；`boot-smp`（`-smp 4`）同样通过，说明该行在单核与多核路径都由真实 `PLATFORM` 打印 |
| 回归覆盖 | 新增 `boot-ime` 场景，QEMU 场景 29 → 30；全量 `python tools\vantheor.py test --timeout 60` 为 31 条 PASS（宿主单测 + `selfhost` 固定点 + 30 个 QEMU 场景），无 `ValueError`/超时 |
| 明确未做 | IPv6 无扩展头、分片、DAD/SLAAC、多路由器与地址生命周期；slirp 不回送 ICMPv6 echo/UDP 数据，因此没有 IPv6 数据面证据；TLS 未实现。输入法只有单音节前缀查表，没有词组/整句、词频、多音字上下文、模糊音与自造词；内核未把翻页键接到方向键；输入法只接终端窗口，编辑器仍是 ASCII。多架构只有接口：AArch64/RISC-V 没有实现，QEMU 套件里也没有对应机器，不能声称多架构启动 |

## 2026-12-09 OTA 与恢复环境：签名更新包、跨启动确认与尝试上限回退

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主单测（`vantheor-ota`，11 项） | `bundle_encoding_binds_generation_and_files`（代次与文件改变字节、编码稳定、条目按声明顺序）、`bundles_refuse_empty_paths_and_overflow`、`stage_requires_a_signature_from_the_configured_verifier`（全零 `Unsigned`、改字节 `BadSignature`、未配置校验器时真签名也 `Unsigned`）、`stage_refuses_generations_at_or_below_the_floor`、`stage_refuses_a_second_bundle_while_one_is_pending`（`InFlight`）、`begin_boot_is_idle_with_nothing_staged`、`attempts_end_in_a_rollback_and_the_floor_stays`（两次尝试后第三次判 `RolledBack`，floor 不变，可重新排入）、`confirm_advances_the_floor_and_needs_a_pending_generation`、`explicit_rollback_drops_the_pending_generation`、`journal_round_trips_and_corruption_is_refused`（校验字节/长度/非法尝试数三种损坏都返回 `None`）、`counters_track_each_decision` + 错误名 |
| 更新包签名是真实 Ed25519 | `boot-ota-1` 串口 `VANTHEOR ota: reject reason=unsigned generation=2`（全零签名）、`reject reason=bad-signature generation=2`（签名首字节异或后验签失败）、`reject generation=1 reason=anti-rollback`（签名正确但代次不高于 floor） |
| 载荷写入并回读 | `VANTHEOR ota: apply generation=2 files=2 verified=2 bytes=55`：两个文件写入后逐个从盘上读回并比对 SHA-256，随后 `staged generation=2 slot=B journal=saved`，日志本身也回读比对 |
| 尝试上限触发回退 | `VANTHEOR ota: rollback generation=3 attempts=2 state=rolled-back` 与 `VANTHEOR recovery: reason=attempt-limit generation=3 restored=1 files=2 verified=2`：独立更新器排入代次 3 后连续三次启动都不确认，回退例程重写最近可用载荷并逐个验证 |
| 日志跨重启保留 | `boot-ota-2`：`VANTHEOR ota: journal floor=1 pending=2 tries=0 source=volume`（第一次是 `source=default`） |
| 重新校验后才确认 | `VANTHEOR ota: boot generation=2 attempt=1 state=pending` → `VANTHEOR ota: confirmed generation=2 floor=2 journal=saved`：确认前把盘上两个载荷与包内摘要逐一比对，全部一致才推进 floor；不一致走 `rollback ... reason=payload-digest` 并恢复 |
| A/B 启动槽复用 | `VANTHEOR persist: state boots=2 slot=B pending=B result=pending`（第一次 `boots=1 slot=A pending=B result=staged`）：OTA 通过 `persist::stage_next` 排下一个槽，未确认的槽仍由 `BootSlot::begin` 在尝试上限后回滚 |
| 汇总行由更新器读回 | `summary floor=2 pending=none staged=0 confirmed=1 rollbacks=0 rejections=0`（第一次为 `floor=1 pending=yes staged=1 confirmed=0 rollbacks=0 rejections=3`）：每个数字来自更新器自身；待试代次仍在而 floor 已到达该代次即停机 |
| 无盘降级 | 不带数据盘的场景打印 `VANTHEOR ota: unavailable reason=no-volume state=memory-only` 并继续启动，`BOOT_TAIL` 只断言 `VANTHEOR ota: ` 前缀 |
| 回归覆盖 | `BOOT_TAIL` 新增 1 条前缀行，QEMU 场景 28 → 29（新增 `boot-ota`，两次启动同一数据盘）；全量 `python tools\vantheor.py test --timeout 60` 为 30 条 PASS（宿主单测含新增 `vantheor-ota` 11 项 + `selfhost` 固定点 + 29 个 QEMU 场景），无 `ValueError`/超时 |
| 明确未做 | 更新替换的是数据区载荷文件，不是引导介质上的内核/加载器镜像（内核仍无写引导介质路径），因此没有镜像级 A/B 系统更新；没有下载器、差分补丁、断点续传、灰度与回滚窗口配置、更新通道与元数据服务；恢复是内核内例程而不是独立分区/独立内核；签名密钥来自内核熵池而非 TSC 抖动；日志只保存 floor/pending/tries，不保存更新历史 |

## 2026-12-09 软件包管理与应用商店：依赖求解、签名清单、升级与回滚

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主单测（`vantheor-package`，13 项） | `versions_parse_compare_and_print`（`1.10.2 > 1.9.9`，`1.0`/`1.0.0.1`/`1..0`/`1.0.x` 全部拒绝）、`catalogue_refuses_duplicates_and_bad_names`（空名、同 `(名字,版本)` 重复、依赖超过 4 条、自依赖；同名新版本另占一项且查询取最高）、`install_pulls_dependencies_first`（安装 `studio` 得 `Ok(3)`，顺序为 `base,gfx,studio`）、`installing_twice_is_refused`（`AlreadyInstalled`，已装数不变）、`unsigned_and_forged_manifests_are_refused`（全零签名 `Unsigned`、改一个字节 `BadSignature`、未设校验器时 `Unsigned`）、`missing_dependency_leaves_nothing_installed`（零提交）、`dependency_minimum_version_is_enforced`（`tool` 要求 `base>=2.0.0` 时 `DependencyVersion`，先装旧 `base` 也不行）、`dependency_cycle_is_refused`（`a↔b` 判 `Cycle`）、`uninstall_refuses_packages_in_use`（依赖者在时 `InUse`，先卸载依赖者后依次成功）、`upgrade_keeps_previous_version_and_rolls_back`（升到 1.2.0、再升 `NoUpgrade`、回滚回 1.1.0、二次回滚 `NoRollback`）、`upgrade_installs_new_dependencies_and_forged_signature_is_refused`（升级顺带装 `extra`，伪造签名在有更新版本时可被识别）、`rollback_is_refused_when_a_dependent_needs_the_new_version`（`app` 要求 `lib>=3.0.0` 时回滚到 2.0.0 返回 `DependencyVersion`，卸掉 `app` 后可回滚）、`encoding_binds_name_version_and_dependencies`（规范字节随名字/版本/依赖变化且稳定） |
| 依赖真的先装 | `boot-release` 串口 `VANTHEOR package: install name=studio count=3 order=base,gfx,studio`：解析把两个依赖排在前，`base=1.0.0`、`gfx=1.1.0` 与目录一致；顺序或版本不符即停机 |
| 未签名与伪造签名被拒 | `VANTHEOR package: reject name=mail reason=unsigned` 与 `VANTHEOR package: reject name=mail reason=bad-signature`：零签名在校验前判 `Unsigned`，把签名首字节异或后由真实 Ed25519 校验判 `BadSignature`，两次都没有写入已装表 |
| 最低版本与依赖环 | `VANTHEOR package: reject name=tool reason=dependency-version`（`tool` 要 `base>=2.0.0`，已装 1.0.0）与 `VANTHEOR package: reject name=cyc-a reason=cycle`（`cyc-a`/`cyc-b` 互相依赖），两者都在规划阶段被拒，已装数不变 |
| 在用的包不能卸载 | `VANTHEOR package: reject name=base reason=in-use`：`studio` 依赖 `base`，卸载返回 `InUse` |
| 升级与回滚 | `VANTHEOR package: upgrade name=gfx from=1.1.0 to=1.2.0` 后 `VANTHEOR package: rollback name=gfx version=1.1.0`：升级来自一次目录刷新（`add` 新版本），回滚恢复的是被替换的清单，槽位里没有第二个「上一版」时再回滚是 `NoRollback`（自检断言） |
| 卸载释放依赖 | `VANTHEOR package: remove name=studio installed=2`：卸载顶层包不连带删除依赖，`VANTHEOR package: summary installed=2` 与断言一致 |
| 汇总行由仓库读回 | `VANTHEOR package: summary installed=2 installs=3 upgrades=1 removals=1 rollbacks=1 denials=6`：已装数、安装次数（按包计）、升级、卸载、回滚与拒绝次数全部来自仓库自身计数；结束时已装数不为 2 或 `studio` 仍在表里即停机 |
| 账本一致 | 三条 `kind=boot subject=package`（`install-studio`/`reject-unsigned`/`reject-in-use`）进入 64 槽审计环，`VANTHEOR attest` 链头与离线重算一致（`verify_attestation` 通过），说明新增事件没有破坏 `seq\|kind\|subject\|object\|status\|tick` 规范 |
| 回归覆盖 | 4 条新增行进入 `BOOT_TAIL`，28 个 QEMU 场景（含 `-smp 4`）逐条断言；全量 `python tools\vantheor.py test --timeout 60` 为 29 条 PASS（宿主单测含新增 `vantheor-package` 13 项 + `selfhost` 固定点 + 28 个 QEMU 场景），无 `ValueError`/超时 |
| 明确未做 | 没有归档格式、下载器、增量补丁与落盘的安装数据库；没有应用商店 UI（评分/评论/截图/搜索）、没有网络源与镜像校验、没有按用户或按组的安装权限、没有多版本共存与并行安装、没有安装脚本与触发器；清单与载荷都编进镜像，签名密钥由 TSC 搅拌派生（不是 CSPRNG） |

## 2026-12-09 用户与账户管理：密码哈希、锁定策略与 MFA

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主单测（`vantheor-account`，14 项） | `registers_and_logs_in_without_mfa`、`wrong_password_counts_and_clears_on_success`、`third_failure_locks_and_expiry_allows_login`（第 3 次失败返回 `Locked`、`state(now)` 为 `Locked{until=now+100}`、锁定期内正确密码也被拒、到期后可用且计数清零）、`unlock_clears_the_lockout_early`、`password_policy_rejects_weak_secrets`（过短/无数字/无字母/空格/控制字符/超长 + 被策略拒绝的注册不占槽位）、`groups_gate_authorization`、`mfa_challenge_then_code_opens_the_session`、`wrong_code_keeps_the_challenge_and_bad_state_is_refused`、`challenge_expires_and_the_code_cannot_be_replayed`（超时为 `ChallengeExpired`，同一份码二次输入为 `ReplayedCode`，下一步的码可用）、`switch_requires_a_session_and_fails_closed`、`password_change_needs_the_current_secret`、`rejects_empty_duplicate_and_overflowing_registrations`、`unknown_names_report_nothing`、`totp_codes_change_per_step_and_stay_six_digits` |
| 密码只以摘要形式保存 | 账户表里没有明文：`derive(盐, 密码)` = `SHA-256(盐 ‖ 密码)` 再迭代 512 轮 `SHA-256(摘要 ‖ 盐)`，比对用整段摘要相等；`set_password` 只重算摘要、盐不变。同一实现来自 `crates/integrity`，宿主单测与内核用的是同一份 SHA-256 |
| 错密码被拒并计数 | `boot-release` 串口 `VANTHEOR account: deny user=admin reason=bad-password failures=1`，账户失败计数为 1，会话仍为空 |
| MFA 挑战不建会话 | `VANTHEOR account: mfa user=admin state=challenge`：正确密码只把账户置为挑战态，`session()` 为 `None`；用当前步的 `totp(密钥, step)` 才得到 `VANTHEOR account: session user=admin since=318 mfa=1` |
| 组决定授权 | `VANTHEOR account: group user=admin audit=1 users=0`：`authorize` 只对当前会话的账户判定，未登录恒为假 |
| 锁定与解锁 | 三次错密码后 `VANTHEOR account: lockout user=guest failures=3 until=418`（`until = 当时 tick + 100`），此时正确密码返回 `Locked`；`users.unlock` 之后 `VANTHEOR account: unlock user=guest session=guest` |
| 切换是重新认证 | `VANTHEOR account: switch from=guest to=admin mfa=1`：切换先丢弃旧会话，`admin` 有 MFA，所以挑战期间无人登录，只有下一步的码能完成切换 |
| 改密走同一策略 | `VANTHEOR account: password user=guest policy=rejected change=ok`：错误当前密码被拒、弱密码（`weak`）按策略拒绝、合法新密码生效，随后旧密码登录失败、新密码成功 |
| 汇总行由账户表读回 | `VANTHEOR account: users=2 logins=4 denials=7 lockouts=1 policy=2 challenges=2 mfa=2 session=none`：账户数、登录次数、拒绝次数、锁定次数、策略拒绝、挑战次数、MFA 成功次数与最终会话状态全部来自表自身计数；账户数不为 2 或结束时仍有会话即停机 |
| 账本一致 | 三条 `kind=boot subject=account`（`deny-bad-password`/`login-admin-mfa`/`lockout-guest`）进入 64 槽审计环，`VANTHEOR attest` 链头与离线重算一致（`verify_attestation` 通过），说明新增事件没有破坏 `seq\|kind\|subject\|object\|status\|tick` 规范 |
| 回归覆盖 | 4 条新增行进入 `BOOT_TAIL`，28 个 QEMU 场景（含 `-smp 4`）逐条断言；全量 `python tools\vantheor.py test --timeout 60` 为 29 条 PASS（宿主单测含新增 `vantheor-account` 14 项 + `selfhost` 固定点 + 28 个 QEMU 场景），无 `ValueError`/超时 |
| 明确未做 | 账户只在内存里、每次启动重建（无落盘账户库）；无控制台登录提示、无按用户隔离的文件权限与进程属主、无 PAM/会话总线、无密码过期与历史、无硬件令牌与恢复码；TOTP 的步长取自 100 Hz 调度 tick 而不是墙钟，盐与 MFA 密钥来自内核熵池（SHA-256 计数器模式 DRBG）而非 TSC 抖动 |

## 2026-12-09 SMP 收尾：每核运行队列、线程窃取与跨核唤醒（`-smp 4`）

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主单测（`vantheor-runqueue`，10 项） | `an_empty_table_keeps_the_processor`、`the_first_thread_switch_is_a_switch`、`round_robin_alternates_between_ready_threads`（3 线程轮转 1→2→0→1→2）、`the_only_thread_keeps_the_processor_without_a_switch`（独占时不切换也不加计数）、`an_idle_processor_needs_two_waiting_threads_to_steal`（1 个等待线程时 `Keep` 且 `migrations=0`，第 2 个出现才 `Switch` 并迁移）、`a_pinned_thread_never_moves`、`stealing_prefers_the_newest_migratable_thread`、`dispatch_counts_stay_per_processor`、`a_thread_placed_on_another_queue_runs_there`、`invalid_indices_and_an_exhausted_table_are_refused` |
| 每个核都在派发 | `boot-smp` 串口 `VANTHEOR sched: queues cpus=4 dispatched=0:312,1:1,2:1,3:1 migrated=2 steals=2 pinned=2`：BSP 312 次切换，3 个 AP 各 1 次（各接管一个被放置/被窃取的空闲线程），`dispatched==0` 的在线核会让内核停机 |
| AP 真的执行线程 | `VANTHEOR scheduler: kernel threads=6 limit=64 idle_ticks=1034`：迁移到 AP 的空闲线程在 AP 的定时中断里被反复恢复（每次 `dispatch` 都累加该线程 tick），而 `ap ticks=1:313,2:312,3:311 stalled=0` 说明各核定时器与线程共存 |
| 负载均衡（窃取） | 第 1 个额外线程用 `spawn_on` 放到第一个 AP，其余 3 个留在 BSP 队列；`migrated=2 steals=2` 表示两个空闲 AP 各从 BSP 队列窃取了一个线程，之后 BSP 仍保留 `thread_b` + 1 个线程继续轮转（`preemption verified switches=315 a=4 b=104`） |
| 跨核唤醒 IPI | `VANTHEOR sched: wake ipi sent=1 received=1`（向量 0x24）：`spawn_on` 放置线程后立即唤醒目标核，不等下一个 10 ms 周期；断言同时要求 `received<=sent`，`cpus>=2` 时 `sent!=0` |
| 固定线程不迁移 | `pinned=2`（启动线程与 IPC 线程）：`thread B` 的串口行仍按旧次序出现在 BSP 上，`b=104` 且 `ipc: received "hello from thread B"` 照旧成立；`boot-smp` 断言 `pinned==2` |
| 单核不退化 | `boot-release`（`-smp 1`）：`VANTHEOR sched: queues cpus=1 dispatched=0:318 migrated=0 steals=0 pinned=2`、`wake ipi sent=0 received=0`；两条新行已进 `BOOT_TAIL`，28 个单核场景全部断言 |
| 稳定性未被破坏 | `stability: soak ticks=300 switches=300 ... heap_delta=0 frame_delta=0`、`shared=934 per_cpu=934 lag=0 processors=3`、`tlb shootdown acks=3 vector=35 epoch=2`（`boot-smp` 全流程跑到 `VANTHEOR session: ready`） |
| S3 回归（新调度暴露的真实缺陷） | 第一次全量回归在 `boot-power-cycle` 超时：唤醒后第一个 tick `fatal exception vector=14 ... cr2=0x0`。原因是唤醒等于从复位起来、`IA32_GS_BASE` 被清空，而新的派发路径每次中断都要读 `gs:[0]` 取核索引。`smp::reinstall_gs()` 在 `after_wake` 里重装 per-CPU 基址并打印 `VANTHEOR power: resumed percpu=gs`，重跑通过：`boots=2 reset=acpi:0x0cf9:0x0f s3=1 runstate=suspended->running guest_resumed=1`，唤醒后 `command="echo resumed" reply="resumed" commands=20` |
| 全量回归 | `python tools\vantheor.py test --timeout 60`：29 条 PASS（宿主单测含新增 `vantheor-runqueue` 10 项 + `selfhost 固定点成立` + 28 个 QEMU 场景），无 `ValueError`/超时 |
| 明确未做 | 无优先级/截止期/线程退出与槽位回收；窃取只在「本核无可跑线程 + 受害者等待 ≥2」时发生，不做周期再平衡、NUMA 与缓存亲和；用户进程仍只在 BSP 上抢占，跨核 `shm` 可见性未回归；`boot-smp` 只断言「每个核至少 dispatch 一次 + 至少一次迁移」，不承诺固定分配比例 |

## 2026-12-09 系统服务管理：依赖拓扑启动与失败联动

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主单测（`vantheor-service`，9 项） | `starts_dependencies_before_dependents`（把 `vfs←storage` 注册在 `storage` 之前，钩子调用顺序仍是 `storage`、`vfs`）、`priority_breaks_ties_between_ready_services`（同时就绪时按 200/100/10 跑）、`equal_priority_keeps_registration_order`、`refused_hook_blocks_dependents_without_starting_them`（`store` 返回 `Err`，`vfs`/`shell` 变 `Blocked` 且钩子调用次数恰为 1）、`unknown_dependency_fails_the_naming_service`、`cycle_is_reported_instead_of_started`（`a↔b` 互赖时钩子调用 0 次、两者 `Failed reason=dependency cycle`）、`manual_services_stay_registered`、`rejects_duplicates_empty_names_and_overflow`、`status_reports_are_bounded_by_the_table` |
| 启动顺序 | `boot-release` 串口 `VANTHEOR services: registered=6 started=6 failed=0 blocked=0`，审计账本里六条 `kind=boot subject=<服务名> object=running` 的先后为 `memory` → `ipc` → `vfs` → `sched` → `gfx` → `wm`，与注册优先级一致 |
| 钩子是真实探针 | 每个服务的启动钩子读子系统当前状态（`memory::free_frame_count()`+`heap::stats()`、`ipc::ready()`、`fs::with(node_count)`、`sched::threads()`、`gfx::dimensions()`、`wm::window(0)`），而不是沿用启动流程里的假定；任一为假即 `failed`，依赖它的服务转 `blocked`，内核在 `VANTHEOR services:` 行之后打印 `error: service start incomplete` 并停机 |
| 账本一致 | 六条服务事件进入既有 64 槽审计环，`VANTHEOR attest: records=64 head=…` 与离线重算的链头仍逐字节一致（`verify_attestation` 通过），说明新增事件没破坏 `seq|kind|subject|object|status|tick` 规范 |
| 单核/多核一致 | `BOOT_TAIL` 新增该行后，`boot-release` 与 `boot-smp`（`-smp 4`）输出同一条计数，其余 26 个 QEMU 场景也逐条断言；全量 29 条 PASS（宿主单测 + `selfhost 固定点成立` + 28 个 QEMU 场景） |
| 明确未做 | 只有内核态启动期服务表：无用户态服务控制 API（手动 start/stop/restart）、无守护式重启监督、无每服务权限与资源配额、无定时任务与系统事件总线；可写卷（`persist`）按设计允许 memory-only 启动，故未注册为服务，避免无数据盘时恒报失败 |

## 2026-12-09 SMP 第三步：TLB shootdown 与跨核原子计数（`-smp 4`）

| 验收 | 实测结果 |
| --- | --- |
| IPI 广播往返 | `VANTHEOR smp: tlb shootdown acks=3 vector=35 epoch=2`：trampoline 页做 writable→code 两轮属性变更，每轮都由 BSP 广播 IPI 并等到 3 个 AP 全部 ack；少于上线核数即返回错误 |
| 迟到 ack 不可混用 | AP 侧先读 epoch/地址再 `invlpg`，ack 前再比对 epoch；轮次不匹配的 ack 不计入，避免上一轮的回执为新一页背书 |
| 共享映射自动广播 | `map_mmio_page`/`map_low_page`/`remap_data_page`/`remap_code_page` 在本地 `invlpg` 后调用 `smp::shootdown`，失败即向上返回错误；AP 启动期间的广播因 `STARTED=0` 为空操作 |
| 上线语义 | AP 先 `sti` 再置 online，保证"online"等价于"可接收并回应 IPI"，不会把还在启动的核算作收件人 |
| 跨核原子计数 | `VANTHEOR smp: shared=971 per_cpu=971 lag=0 processors=3`：3 个 AP 各自 ~325 次定时中断累加到同一个 `AtomicU64`，与各核 tick 之和一致，`lag` 未超过"每核一个在飞处理"的上界 |
| 失败判据 | `shared < per_cpu` 或 `lag > 3` 视为丢更新；`acks != 上线核数` 视为广播失败；两者都会让内核在报告处停机 |
| 明确未做 | 每核运行队列与负载均衡仍未实现（AP 只跑 idle + 两个中断），用户进程与内核线程仍只在 BSP 上调度；`boot-stability` 的抢占语义未改变 |

## 2026-12-09 SMP 第二步：AP 启动、每核 GDT/TSS/定时器与 GS 基址（`-smp 4`）

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 低端 trampoline | `kernel/src/arch/ap_trampoline.S` 的 `.code16 → .code32 → .code64` 三段被拷进 0x8000；BSP 用 `sgdt`/`sidt` 取内核 GDT/IDT，补丁 GDTR 地址、far-jump 目标、CR3 与每核栈/入口/索引。实测 AP 一路走到 64 位入口，无需 16 位绝对寻址 |
| W^X 不破坏 | 0x8000 先 `memory::map_low_page` 建可写映射（仅用于拷贝），补丁完再 `remap_code_page` 只留可执行；两个状态从不同时存在，`wx audit` 仍 `violations=0` |
| 每核 GDT 与 `ltr` | 首次实测在 `ltr 0x28` 触发 `fatal exception vector=13 error=0x28`：BSP 的 `ltr` 已把共享 GDT 的 TSS 描述符标成 busy。改为每核一份 GDT 拷贝（类型 0xB 改回 0x9）后通过；拷贝放堆上并长期原地保留，供中断门解析 0x08 选择子 |
| AP 上线数量 | `-smp 4` 下 `VANTHEOR smp: ap online=3 cpus=4 bsp=0 vector=34 gs=percpu`，单核场景打印 `ap online=0 cpus=1` |
| 每核定时器 | `VANTHEOR smp: ap ticks=1:325,2:324,3:322 total=971 stalled=0`（次数随每次启动变化，但必须全部 > 0）；`stalled != 0` 会让内核在浸泡报告后停机 |
| 向量分配 | 首版把 AP 定时器放在 0x21，结果与 PS/2 键盘（IRQ1→33）撞车，`boot-interactive` 的 `sendkey` 全部被 AP 分支吞掉、60 s 超时；改用 0x22 后该场景恢复 PASS。这是一条必须保留的约束：设备向量表要与 AP 定时器互斥 |
| 单核不回归 | 其余 QEMU 场景全部 `-smp 1`，新增的两行 `VANTHEOR smp: ap online=` / `ap ticks=` 已加入 `BOOT_TAIL`，因此每个场景都在验证单核路径；全量 29 条 PASS（宿主单测 + `selfhost 固定点成立` + 28 个 QEMU 场景）。中途两次失败分别报 `CODE.fd` 被占用与 monitor 端口 bind 失败（宿主环境），重跑通过 |
| 明确未做 | AP 只跑自己的定时器与 `hlt` 空闲循环：没有每核运行队列与负载均衡（调度仍是 BSP 单执行流），没有 IPI/TLB shootdown，没有跨核 `shm` 可见性回归，因此不声明多核调度成立 |

## 2026-12-08 SMP 第一步：MADT 处理器表（`-smp 4`）

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 固件表解析 | 宿主单测：双核 fixture `lapic_ids()=[0,1]`；把第二个 LAPIC 的 flags 清零后重算校验和，`cpus=1`、`lapic_ids()=[0]`（禁用核必须被跳过） |
| 四核启动 | `boot-smp` 用 `qemu_command(..., smp=4)` 启动，串口给出 `VANTHEOR smp: cpus=4 bsp=0 apic_ids=0,1,2,3` |
| 表与运行核一致 | 测试断言 `bsp` 必须出现在 `apic_ids` 里；本次 `bsp=0`、表为 `0,1,2,3` |
| 数量与唯一性 | 4 个 ID、去重后仍为 4 个、排序后恰为 `[0,1,2,3]`；`cpus` 与 ID 个数必须同时为 4 |
| 不回归单核 | 其余 27 个 QEMU 场景仍用 `-smp 1`（`smp` 默认值），全量 29 条 PASS |
| 明确未做 | AP 没有被启动：`-smp 4` 下另外三核停在固件 SIPI 等待状态，调度仍只有 BSP 一条执行流；本场景只证明处理器枚举正确，不证明 SMP 调度 |

## 2026-12-08 驱动框架：设备表、匹配、签名白名单与回滚

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

场景 `boot-drivers` 一次挂上 AHCI、e1000、xHCI + USB 键盘、virtio-gpu、AC'97 与 ICH9 SMBus
（`qemu_command(..., network=True, gpu=True, audio=True, usb=True)`），把注册表每条路径都跑一遍：

| 验收 | 实测结果 |
| --- | --- |
| 签名白名单 | 清单内签名与白名单在同一次构建产出：`VANTHEOR drivers: signature driver=nvme-unsigned version=1 verify=rejected reason=not-in-signed-manifest` → `VANTHEOR drivers: manifest declared=12 signed=11 rejected=1 hybrid=ok`；被拒的 `nvme-unsigned` 驱动即使链接进内核也没有绑定任何设备（同名的已签名 `nvme` v1 见 NVMe 一节） |
| 冲突检测 | `ahci`（优先级 90）与 `pci-ata-legacy`（40）都声明类 0x01/0x06：`conflict winner=ahci priority=90 loser=pci-ata-legacy priority=40 device=pci:00:1f.2`，落选者不再获得设备 |
| 能力校验 | `smbus` v2 声称 BAR4 是内存窗口，而该功能只解码 I/O BAR：`capability driver=smbus version=2 field=mmio-bar result=denied device=pci:00:1f.3` |
| 版本回滚 | 被拒后自动落到同名前一个版本：`rollback driver=smbus from=2 to=1 reason=capability device=pci:00:1f.3`；v1 的桩探测如实失败：`fail device=pci:00:1f.3 driver=smbus version=1 state=failed reason=smbus: controller programming unsupported` |
| 真实驱动绑定 | 6 条 `match … state=active cycles=… caps=… bus_master=1`：`xhci`(pci:00:01.0)、`e1000`(00:02.0)、`virtio-gpu`(00:03.0)、`ac97`(00:04.0)、`ahci`(00:1f.2) 与 USB 侧 `match device=usb:1 driver=usb-hid version=1 priority=70 state=active` |
| 探测计时 | 驱动探测早于 100 Hz 定时器，`sched::timer_ticks()` 恒为 0，因此改用 TSC：e1000/AHCI 等行给出非零 `cycles=`；测试只断言字段存在，不把绝对周期数写死 |
| 汇总一致性 | `summary registered=11 signed=11 rejected=1 devices=10 matched=7 active=6 failed=1 denied=1 conflicts=1 rollbacks=1`；测试还断言 `registered+rejected=declared`、`active+failed=matched`、`devices>matched`（至少一台设备无人认领） |
| 每次启动 | `BOOT_TAIL` 加入 `VANTHEOR drivers: summary `，所以 `boot-release`、`boot-debug-exit` 等所有场景都必须打出汇总行；`boot-hda` 追加 `driver=hda version=1 priority=85 state=active` |
| 全量回归 | 宿主单元测试 + `selfhost` 固定点 + 27 个 QEMU 场景 PASS，共 28 条 PASS |

范围边界：注册表只覆盖内核里真实存在的 7 个驱动（含已签名的 `nvme` v1），外加 1 个故意失败的 `smbus` 桩与 1 个常驻的未签名
`nvme-unsigned` 反例；`pci-ata-legacy` 只是冲突用例，没有 IDE/ATA PIO 实现。没有用户态驱动框架、
驱动沙箱（只做内核态能力声明校验）、热更新/在线更新、崩溃转储解析、兼容性数据库与厂商 SDK；
清单里 Wi-Fi/蓝牙、打印、摄像头、指纹、电池/热区等类别没有可验证设备与厂商文档，未实现也不声明。

## 2026-12-08 网络栈：ARP 缓存、IPv4 分片重组、主动/被动连接并存

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| ARP 缓存命中 | boot 时对网关解析两次：`VANTHEOR net: arp request target=10.0.2.2 tx=1` → `arp reply … mac=52:55:0a:00:02:02` → `VANTHEOR net: arp cache target=10.0.2.2 mac=52:55:0a:00:02:02 hit=yes entries=1 hits=1 misses=1 status=ok`：第二次没有再发请求，计数 `hits=1 misses=1` 说明命中与未命中各一次 |
| 分片重组 | `boot-net` 里 `fragment_selftest` 用内存构造的两片 UDP 报文驱动真实路径：`fragment id=23130 offset=0 bytes=16 mf=1 total=0 written=16 state=partial` → `fragment id=23130 offset=16 bytes=24 mf=0 total=40 written=40 state=complete` → `fragment reassembled id=23130 source=10.0.2.15 protocol=udp bytes=40 parts=2 datagrams=1` → `fragment selftest parts=2 bytes=40 datagrams=1 ok=1`；重组后 40 字节与原始载荷逐字节相同，说明偏移落盘、总长与首部校验和重建都对 |
| 分片拒绝 | 同一路径对 DF 置位的分片打印 `fragment id=… dropped=df` 并丢弃，不会把分片当完整报文交给 TCP 解析 |
| 被动连接 | `tcp listen port=2323` → `tcp syn peer=10.0.2.2:60033 irs=… iss=… state=syn-received` → `tcp established peer=… snd_wnd=65535 rcv_wnd=4096` |
| 主动连接由入站触发 | 监听端一进入 `Established` 就排队出站连接：`tcp connect scheduled reason=inbound-established target=10.0.2.2:2324`，随后 `tcp connect target=10.0.2.2:2324 local_port=40330 … state=syn-sent`，且本地端口不是 2323（两个端点各有自己的端口） |
| 两连接并存 | 串口同一段时间里出现 `tcp concurrent server=established client=syn-sent` → `client=established` → `client=closed`：监听端在整个出站握手与请求/响应期间一直是 `established`，旧实现（单端点两种角色）会在这里退化成 `syn-sent` |
| 两连接互不干扰 | 服务端仍按测试预期丢掉第一次回声并重传：`tcp retransmit segment=data attempt=1 reason=injected-drop bytes=12` → `attempt=2 sent=yes`，`tcp closed state=closed received=12 echoed=12 retransmits=1`；客户端独立完成：`tcp client response bytes=22 total=22 payload="VANTHEOR-CLIENT-OK 200"` → `tcp client fin state=fin-wait` → `tcp client closed state=closed responses=1 bytes=22 retransmits=0` |
| 断言方式 | 两条连接各自收尾，事件可能交错，所以收尾 5 条标记按"存在性"断言；前面的握手与并发状态仍按全局顺序断言，避免把偶发交错当成失败 |
| 全量回归 | 宿主单元测试 + `selfhost` 固定点 + 26 个 QEMU 场景 PASS（`boot-net` 连续两次通过），共 27 条 PASS |

范围边界：ARP 表 8 条、只在解析应答时填充，不从数据帧学习、没有老化；分片只有 2 个槽 × 1400 字节，
不支持重叠分片、乱序跨槽合并与超时清理，超长分片直接丢弃；TCP 是"两个各承载一条连接的端点"，没有监听
队列、多连接表、拥塞控制、窗口缩放与时间等待状态（TIME_WAIT 仍直接进入 Closed）；IPv4-only、单网卡、
无 IPv6 与分片发送（不分片，只重组）。

## 2026-12-08 显式共享内存（只有 fork 的写时复制页 → `shm_create/map/unmap/close`）

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 段的创建 | 新场景 `boot-shm` 里 `run shm` 后：`VANTHEOR shm: create pid=1 id=1 pages=2 bytes=8192 segments=1`——8192 字节按页向上取整成 2 页，段表里只有这一条 |
| 窗口落点 | 第一次 `VANTHEOR shm: map pid=1 id=1 base=0x8000100000 pages=2` 正好落在用户窗口第 1 MiB 的共享窗口起点；第二次 `base=0x8000102000` 是紧邻的下一个两页空段——同一进程的两个映射不重叠 |
| 真共享 | 子进程 `pid=2` 写入后退出（`exit pid=2 status=4`），父进程读回的是子进程的字节：串口先打印 `VANTHEOR shm: child overwrote it`，再打印 `VANTHEOR proc: shm shared write seen`。若共享被误做成写时复制，父进程只会看到自己写的 `parent payload` |
| 别名 | 第二次映射的地址与第一次互为别名：父进程通过 `alias` 写入 `parent payload` 后，从 `base` 读回同样内容，于是打印 `VANTHEOR proc: shm second mapping aliased` |
| 写时复制未被破坏 | 同一份日志里仍有 `VANTHEOR memory: cow page=0x800001ffc0 shared=0x1b1000 private=0x1b9000 … pid=1` 与 `private=0x1ba000 … pid=2`：父子各自把自己的栈页分裂成不同私有帧，栈变量在父进程里仍是 1（程序没有打印 `shm stack not private`） |
| 回收 | `VANTHEOR shm: unmap pid=1 base=0x8000102000 pages=2`、`VANTHEOR shm: unmap pid=1 base=0x8000100000 pages=2` 一次摘除整段两页；`VANTHEOR shm: close pid=1 id=1 frames=2 released=2` 说明段自身引用归零后两帧都还给分配器；子进程的 `reclaim pid=2 frames=10` 里包含两条共享叶子，它们归还的是引用而不是帧 |
| 失败路径 | 程序对 `shm_create/map/unmap/close` 的返回值全部检查；日志里没有 `shm create failed`、`shm not shared`、`shm alias diverged`，退出状态 `pid=1 status=0` |
| 装机载荷 | 新增 `/apps/shm` 后装机载荷 11 → 12：`signed=12 verified=12 rejected=0`、`pq anchors=12`、安装摘要 `files=12`；`boot-storage` 的终端应答变为 `SYS 4/4 DATA 13/28 BORROW=8192` |
| 全量回归 | 宿主单元测试 + `selfhost` 固定点 + 26 个 QEMU 场景 PASS（新增 `boot-shm`），共 27 条 PASS |

范围边界：段上限 16 条 × 16 页（64 KiB），共享窗口 960 KiB，满了返回 `u64::MAX`；没有文件后备、没有共享锁或
原子协议、没有权限位（一律可读写不可执行）；`fork` 之所以能共享是因为子进程继承整张用户窗口，内核不会为父与子
分别建立映射；单核 BSP，不存在跨核可见性问题但也没有内存序保证；段 id 在每次启动从 1 开始。

## 2026-12-08 命名管道与 select（4 槽 × 512 B 匿名管道 → 堆上 64 条 × 4 KiB + 命名 + select）

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 描述符表扩容 | 新场景 `boot-select` 里一条 `run select` 同时持有三条管道：`pipe pid=1 read=2 write=3 pipe=0`、`pipe pid=1 read=4 write=5 pipe=1`，随后命名管道的读端落在 `fd=6`、写端落在 `fd=7`——第 8 个描述符确实可用（旧实现 `MAX_FDS=4` 在第二条管道就会失败） |
| 命名管道创建与附加 | `VANTHEOR proc: pipe open pid=1 name="select.chan" mode=0 fd=6 pipe=2 readers=1 writers=0`（读端创建名字）→ `mode=1 fd=7 pipe=2 readers=1 writers=1`（同一进程的写端附加到同一条 `pipe=2`）→ 子进程 `pid=2 … mode=1 fd=2 pipe=2 readers=1 writers=2`：名字在内核内存命名空间里可被另一个进程按名字找到，且 `fork` 后子进程复用了它刚关闭的低位描述符 |
| select 阻塞 | 父进程对掩码 `0x44`（fd2 匿名读端 + fd6 命名读端）调用 `select`，两条管道都空且都有写端，于是 `VANTHEOR proc: select block pid=1 mask=0x44 timeout=200` 存帧进 `Blocked` |
| 就绪位精确 | 子进程先写匿名管道（`pipe write pid=2 pipe=0 bytes=33`），唤醒打印 `VANTHEOR proc: select resume pid=1 mask=0x44 ready=0x4 source=pipe`：只报 fd2，命名管道没有数据也没有 EOF（父进程一直开着写端，因此不会误报可读） |
| 第二次 select | 父进程读走 33 字节、打印 `select payload: hello from child`，再写 1 字节应答（`pipe write pid=1 pipe=1 bytes=1`），第二次 `select block pid=1 mask=0x44`；子进程读到应答后 `pipe open pid=2 … mode=1` 并按名字附加、写入 33 字节，父进程得到 `select resume pid=1 mask=0x44 ready=0x40 source=pipe` 后读出 `select payload: hello from named` |
| 超时路径 | 父进程关掉旧描述符后新建一条空管道（两端都开），`select block pid=1 mask=0x4 timeout=2` 阻塞两 tick 后由定时器路径唤醒：`VANTHEOR proc: select timeout pid=1 mask=0x4 deadline=389`，用户态打印 `select timeout ok`，即返回值为 0 |
| 生命周期 | `exit pid=2 status=3`、`exit pid=1 status=0`，两条 `reclaim pid=2/pid=1 frames=8 free=… reason=wait/exit`：命名管道与 `select` 没有让地址空间或帧泄漏，退出行 `pipes=6` 是这六次真实传输的计数 |
| 传输计数 | 同一份日志里 `pipe write/read` 共 6 条（2 段载荷 + 1 字节应答 + 关闭后的 EOF 读），`boot-pipes` 的既有语义（阻塞、EOF、写时复制）在同一次回归里照旧通过 |
| 装机载荷 | 新增 `/apps/select` 后装机载荷 10 → 11：`signed=11 verified=11 rejected=0`、`pq anchors=11`、安装摘要 `files=11`；`boot-storage` 的终端应答变成 `SYS 4/4 DATA 12/28 BORROW=8192`（11 个载荷 + 借用的 spill-4） |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全绿：宿主单元测试 + `selfhost 固定点成立 字节=17115 函数=65 常量=142` + 25 个 QEMU 场景 PASS（新增 `boot-select`），共 26 条 PASS |

范围边界：描述符表仍是固定 8 槽（没有按需扩容的 fd 表）；管道表是堆上 `Vec` 但上限 `PIPE_LIMIT=64`、
每条 4 KiB，满额时 `pipe`/`open_pipe` 返回 `u64::MAX`；命名管道只存在于内核内存，不落盘、不跨启动、
没有文件节点与权限检查，也没有写端阻塞打开（打开即返回）；`select` 只接受读端位，没有写就绪位与
`except` 集合，超时精度为一个 tick（100 Hz）；仍是单核 BSP，无 SMP。

## 2026-12-08 动态进程表与内核线程表（去掉 8 进程 / 4 线程的固定槽数）

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 进程表按需扩容 | `kernel/src/proc.rs` 的 `TABLE` 是堆上 `Table { entries: Vec<Process> }`，`Table::reserve()` 先找空槽、没有就追加，上限 `PROC_LIMIT=256`。新场景 `boot-wide` 用 `run many` 让父进程连 `fork` 十个孩子，串口出现 11 条 `VANTHEOR proc: start pid=1..11 name=many root=0x…`，11 个 root 互不相同（`0x1ab000`、`0x1b3000` … `0x1d7000`），即 11 个地址空间同时存在 |
| 不是复用旧槽 | `many forked all` 出现在所有 `start` 之后、`many reaped all` 之前：父进程在 `wait` 之前已经把十个孩子都建好，孩子们退出后作为僵尸继续占槽（`ppid` 非 0 时不被自动回收），所以第 11 个进程成立时确实有 11 个槽在用，而不是边退边复用 |
| 回收完整 | 11 条 `VANTHEOR proc: reclaim pid=… frames=8 free=… reason=exit/wait`，每个地址空间 8 帧全部归还；测试要求条数恰为 11，且 `process limit reached`、`many fork failed` 都不出现 |
| 延迟回收队列 | `PENDING` 改成堆上 `Vec`，`free_slot` 直接入队（删除原来的固定 16 项 `Releases` 缓冲）：一次拆链（退出进程 + 被孤立僵尸）不再受批次容量限制，`release_pending` 用 `mem::take` 取走队列 |
| 内核线程表扩容 | `kernel/src/sched.rs` 的槽位是堆上 `Vec<Slot>`（`saved_rsp`/`ticks`/`ready`），上限 `THREAD_LIMIT=64`；启动时除线程 B 外用堆上 8 KiB 栈再拉 4 个空闲线程，启动打印 `VANTHEOR kernel: scheduler ready threads=6 limit=64` |
| 额外线程真被调度 | 浸泡后打印 `VANTHEOR scheduler: kernel threads=6 limit=64 idle_ticks=212`：四个空闲线程的 tick 之和非零，测试断言 `threads=6` 且 `idle_ticks>0` |
| 堆支持大块分配 | `kernel/src/memory/heap.rs::alloc` 改成循环 `grow` 直到请求满足：8 KiB 线程栈与扩容后的进程表 `Vec` 需要多个相邻的 4 KiB arena，旧实现只补一个 arena 就重试，实测会 panic `memory allocation of 8192 bytes failed`；修复后浸泡 `arenas=10 heap_delta=0` 证明扩容后仍无泄漏 |
| 浸泡采样 | 6 个线程轮转下一次唤醒会跨过多个采样点，采样改为按 tick 补齐，`soak ticks=300 switches=300 samples=73 overwrites=15 heap_delta=0 frame_delta=0`，审计环形仍按每 4 tick 一条写满并覆盖 |
| 装机载荷 | 新增 `/apps/many` 后装机载荷 9 → 10：`VANTHEOR volume: file path="/apps/many" bytes=8664 lba=450 signed=1`、`seeded=10 signed=10 verified=10 rejected=0`、`pq anchors=10`、安装摘要 `files=10`；`boot-storage` 的终端应答随之变成 `SYS 4/4 DATA 11/28 BORROW=8192` |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全绿：宿主单元测试 + `selfhost 固定点成立` + 24 个 QEMU 场景 PASS（新增 `boot-wide`） |

范围边界：`PROC_LIMIT=256` 与 `THREAD_LIMIT=64` 仍是硬数字，满额时分别返回 `process limit reached` 与
`kernel thread limit reached`（只报错、不无限扩容）；内核线程没有退出路径，槽位只增不回收（本机最多 6 个
在用）；没有 SMP、没有每核运行队列与 TLB shootdown，管道仍是 4 槽 × 512 B 的匿名管道。

## 2026-12-08 存储分区：系统区/数据区分离与单向溢出

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 区域布局 | 新场景 `boot-storage` 启动即打印 `VANTHEOR storage: layout system_slots=4 data_slots=28 slot_bytes=16384`：`kernel/src/storage.rs` 把可写卷的 32 个槽分成系统区 0–3 与数据区 4–31，`VANTHEOR storage: system files=1 used=32 free_slots=3 misplaced=0` 与 `data files=0 used=0 free_slots=28` 是同一时刻的两区账目 |
| 应用只落数据区 | 同一份日志里 10 个装机载荷的 `VANTHEOR volume: file path="/apps/…"` 全部从 `lba=162`（槽 4）起：`/apps/worker lba=290`、`/apps/many lba=450`；`/boot/state` 仍是 `lba=34`（槽 0）。测试断言所有 `/apps` 文件槽号 ≥4、`/boot/state` <4 |
| 系统区满后自动借用 | 终端连按四次 `spill`（每次写一个 8 KiB 系统态文件）：前三条 `pool=system` 且 `system_free_slots=2/1/0`；第四条 `VANTHEOR storage: spill path="/boot/spill-4" bytes=8192 slot=13 pool=data borrowed=8192 reason=system-region-full system_free_slots=0 data_free_slots=18` 即自动溢出——系统区无空槽时从数据区借一个槽并记下 8192 字节 |
| 反向被拒绝 | `VANTHEOR storage: policy system=system->data user=data overflow=one-way reverse=refused`：单向规则只写在权限表 `storage::allowed` 里，启动时用它自检；数据区分配即使无空槽也不回落到系统区（宿主测试 `slot_ranges_partition_the_table` 断言空区间返回 `NoSpace`、表项数不变） |
| 计数可查 | 终端 `storage` 应答 `SYS 4/4 DATA 11/28 BORROW=8192`，与盘上一致：系统区 4 槽全占（state + spill-1..3），数据区 11 个文件（10 个载荷 + 借用的 spill-4） |
| 盘上核对 | 宿主机直接解析数据盘镜像：`/boot/spill-4` 槽号 13 ≥4、载荷与内核写出的确定性字节逐字节相等；`/apps/worker` 槽号 ≥4；`/boot/state` 槽号 <4 |
| 系统盘未被写 | 测试对启动镜像做 SHA-256 前后比对并要求相等，同时要求数据盘镜像哈希发生变化：会话写了几十个扇区，但没有任何字节进入系统盘 |
| 宿主回归 | `cargo test -p vantheor-fs` 新增 `slot_ranges_partition_the_table`（区间分配、满区不回退、重写不搬槽）；其余 crate 与 Python 5 项照旧通过 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全绿：宿主单元测试 + `selfhost 固定点成立` + 23 个 QEMU 场景 PASS |

范围边界：引导介质对内核仍然只读（没有写路径），因此系统盘一侧只做度量与保证、不做写入；可写卷上的
系统区固定 4 槽（64 KiB 上限）、数据区 28 槽，借用以槽为单位且只在系统区无空槽时发生；没有按字节
增长的动态配额、没有归还借用的回收器、也不自动迁移历史错位文件（只在启动时打印
`layout legacy misplaced=`）。

## 2026-12-08 电源 v3：S3 唤醒续跑（FACS 唤醒向量 + 低内存 trampoline）

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 睡眠前布防 | 终端 `suspend` 先打印 `VANTHEOR power: resume armed vector=0x0800:0x0000 facs=0xf7dd000 length=64 cr0=0x80010033 cr3=0x100000 entry=0x203ffd0`：`hw/resume.rs` 把 16 位 trampoline 写进物理 0x8000，写完再用 `memory::remap_code_page` 去掉可写位（W^X），FACS 的 `firmware_waking_vector` 设为 `0x0800:0x0000`、64 位向量清 0，并回读确认 |
| 真正入睡 | 随后 `VANTHEOR power: suspend s3 control=0x0001 target=0x2401 source=dsdt`，monitor `info status` 从 `running` 变为 `paused (suspended)`；这两条证据分别来自 QEMU 的 runstate 与内核写的 `SLP_TYP|SLP_EN` |
| 唤醒回长模式 | `system_wakeup` 后 monitor 回到 `running`，串口出现 `VANTHEOR power: resumed reason=s3 vector=0x0800:0x0000 cr0=0x80010033 cr3=0x100000 cr4=0x668`：CPU 从实模式恢复睡眠前的 CR0/CR3/CR4，置 PAE/LME/NXE 后切到内核页表；测试断言 armed 与 resumed 的 `vector`、`cr3` 完全相同 |
| CPU 状态重建 | `resumed descriptors=gdt tss idt`、`resumed timer hz=100 base=0x00000000fee00000`、`resumed input config=0x43`，即 `arch::init`、`arch::apic::init`、`hw::init_interrupts`（IOAPIC 重新路由 IRQ1/IRQ12/NIC/SCI）与 `input::enable_interrupts`（含 0xF4，S3 复位后键盘扫描默认关闭）都重新执行过 |
| 会话续跑 | 唤醒后键入 `echo resumed`，串口得到 `VANTHEOR session: command="echo resumed" reply="resumed" commands=20 events=13 frames=4 key_irqs=43`；这是同一份内存里的应用状态（命令计数从 19 续到 20），不是重启后的新会话 |
| 不是冷重启 | 测试断言整份日志里 `VANTHEOR loader: UEFI` 恰好两次（第一次启动 + `reboot` 命令），唤醒既没有第三次启动，也没有出现 `VANTHEOR persist: formatted` |
| 死锁修复 | `suspend` 过去在终端里直接睡眠，而终端运行在应用状态锁内；唤醒后处理输入会等同一把锁。现在命令只置位，由会话主循环在锁释放后调用 `power::suspend`，否则上一条“会话续跑”不可能成立 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全绿：宿主单元测试 + `selfhost 固定点成立` + 22 个 QEMU 场景 PASS（`boot-power-cycle` 打印 `guest_resumed=1`） |

范围边界：唤醒后只重建 CPU 与中断状态，不保存/恢复设备寄存器与内存快照，设备依赖固件（OVMF）的
S3 脚本恢复；没有内存校验、没有 hibernation、没有多 CPU 唤醒；唤醒向量与 FACS 布局按本机
QEMU/OVMF 实测（`facs=0xf7dd000 length=64`），实机尚未验证；`suspend` 仍不可被用户取消。

## 2026-12-08 原生爻言编辑器与 CJK 字形表

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 缓冲区宿主测试 | `cargo test -p vantheor-editor` 13 项通过：行装载丢弃尾部空行、`text()` 往返、按码点移动光标（`定 序号` 4 步、插入汉字后列号 1）、换行复制缩进（`"  "`、列 2）、退格/前删跨行合并、3 级撤销与 3 级重做恢复文本与光标、`Tab` 步进到偶数停位、`scroll_into_view` 跟随光标、着色分类（关键字/文本/名字/标点）、备注与中文数字、列号 1 基诊断与 `line_index()`、`covered_by` 缺字报告 |
| 打开与装载 | 启动脚本用 Dock 第 6 个图标（`Y`）打开编辑器，串口 `VANTHEOR editor: open=1 lines=8 ...`，即 `/apps/演示.爻文` 的 8 行被真实读入缓冲区 |
| 运行 | 编辑器内 `Ctrl+R`（扫描码 0x13 + ctrl 位）编译并运行整个缓冲区，输出栏首行为 `总计 十二 基数 四十`，`runs=1`；这是 `crates/yaoyan` 的编译器与 VM，不是另一套解释器 |
| 诊断 | 末尾 `Enter` + `zz` 后 `Ctrl+K`：`checks=1 errors=1 diagnostic_line=10`。新句子没有 `。`，编译器指向该句结束处（第 10 行），编辑器把光标跳到该行并在左边栏画红条、状态栏显示 `编译错误 第 10 行` |
| 撤销 | 三次 `Ctrl+Z` 依次撤掉两个字符与插入的空行，`lines=8` 回到原文；`Buffer` 用 16 级快照环，满后丢最旧 |
| 保存与回读 | `Ctrl+S` 经 `fs::write_persistent` 写回，`saves=1 bytes=377 readback=1`，回读字节与 `buffer.text()` 逐字节相等（377 B 即 `/apps/演示.爻文` 的原始长度） |
| 串口证据 | `VANTHEOR editor: open=1 lines=8 runs=1 checks=1 errors=1 diagnostic_line=10 saves=1 bytes=377 readback=1 output="总计 十二 基数 四十"`；位置在 `VANTHEOR wm: controls maximize=` 之后、`VANTHEOR font: cjk glyphs=` 之前 |
| 窗口与焦点 | `VANTHEOR apps: session windows=6 commands=13 ...`、`VANTHEOR apps: keyboard focus cycles=6 windows=6` 与 `VANTHEOR apps: keyboard reverse cycles=6 windows=6`：第 6 个窗口被同一套 Tab 环覆盖，指针与键盘都能到达 |
| 字形覆盖 | `VANTHEOR font: cjk glyphs=263 missing=0 table=408`：扫 5 个随附 `.爻文` 中共 263 个非 ASCII 字符，全部命中 `kernel/src/gfx/cjk.rs` 的 408 字表；任一缺失时内核打印 `font table incomplete` 并停驻，不继续启动 |
| 点阵生成 | `python tools/gen_cjk.py <font>` 由 `kernel/src`、`crates/yaoyan/src`、`crates/editor/src` 与样例文本收集字符集，用Noto Serif SC 14 px 渲染成 14×14 单色点阵（每字 14 个 `u16` 行），输出受版本管理的 Rust 表；`特色` 等表外字符在合成器里画空心框 |
| 宿主回归 | 其余 crate 与 Python 5 项照旧通过；`crates/yaoyan` 新增的 `is_keyword` 只是对内部词表的只读暴露，63 项测试不受影响 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全绿：宿主单元测试（含 `vantheor-editor` 13 项）+ `selfhost 固定点成立` + 20 个 QEMU 场景 PASS |

范围边界：这是**内核内原生应用**（同一帧缓冲、同一 input 队列、同一 VFS），不是把外部 IDE 搬进
虚拟机。没有 LSP、自动补全、重构、跳转定义、查找替换、多光标、鼠标文本选区与多文件标签页；
`Tab` 被全局窗口焦点占用，所以缩进用编辑器自己的 2 空格步进；扫描码键盘只产生 ASCII，中文源码
只能从随附文件载入，不能在窗口里键入（没有输入法）；每行着色上限 16 段；`/apps` 下保存只进内存
（该目录只由签名安装器写盘）。终端 `edit <路径>` 与文件浏览器对 `.爻文` 的回车共享同一编辑器实例，
但浏览器只列根目录而 `/` 下没有 `.爻文`，因此后一条分支已实现、本场景未覆盖；`Ctrl` 修饰位是本次
新增的 `Event::Key` 字段，只在 QEMU 键盘路径与脚本回放里实测。

## 2026-12-08 后量子签名与证书链（所有签名改为混合套件）

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| RFC 8554 向量 | `crates/pqsign` 宿主测试逐字节固定 RFC 8554 附录 F 测试用例 1：52 字节公钥、1292 字节 `final_signature`、162 字节消息，`verify` 通过；改一个消息字节、改认证路径末字节、换公钥根、把 LMS 类型从 `0x00000005` 改成 `0x00000006` 后全部拒绝 |
| 签名/验签自洽 | 同一种子两次构树得到相同公钥与相同签名（确定性纪元），第 33 次签名返回 `None`（`2^5=32` 片叶子用尽不重用），跨种子公钥不同 |
| 证书链 | `certificate::verify` 对自签根、根签发的发行者证书均通过；用兄弟密钥验签返回 `Issuer`，改写主题 Ed25519 公钥或序列号返回 `Signature`，把套件号改成 9 返回 `UnsupportedSuite`，说明这些字段都在签发者后量子签名覆盖范围内 |
| 根证书证据 | `boot-release` 打印 `VANTHEOR release: certificate root serial=1 name=vantheor-root pq=lms-sha256-m32-h5 verify=ok root=0a9aac3160a6a7f5` |
| 发行者证书证据 | `VANTHEOR release: certificate leaf serial=2 name=vantheor-release issuer=0a9aac3160a6a7f5 ed25519=a5812e7f1b837811 pq=a3916ef6c1ed8a12 verify=ok`；测试断言 `issuer == root` 的 key id、`ed25519` 与清单签名所用公钥一致 |
| 混合清单签名 | `VANTHEOR release: signature hybrid ed25519+lms-sha256-m32-h5 verify=ok signer=a5812e7f1b837811 root=0a9aac3160a6a7f5 manifest=1077 bytes volume_digests=9`；内核要求 Ed25519 与 LMS 两半同时通过，且 LMS 必须来自证书里的发行者公钥而不是根 |
| 卷内容锚定 | `boot-volume` 第二次启动：`VANTHEOR volume: mounted=1 loaded=5 seeded=0 nodes=11 signed=9 verified=9 rejected=0` 与 `VANTHEOR volume: pq anchors=9 source=release-certificate`，测试要求 `anchors == 9` |
| 篡改仍然被拒 | `boot-signature`：改 `/apps/echo` 一个字节并重算 CRC 与元数据校验和后，`VANTHEOR volume: rejected path="/apps/echo" reason=signature`，汇总 `verified=8 rejected=1`，`pq anchors=8`（该文件在 Ed25519 这一关已被拦下，未进入摘要比对） |
| 安装记录签名 | `boot-install` 第二次启动：`VANTHEOR install: stamp path="/boot/installed" bytes=111 digest=f3b8972d… match=yes` → `VANTHEOR install: stamp signature hybrid ed25519+lms-sha256-m32-h5 verify=ok` → `VANTHEOR install: verified digest=f3b8972d… files=9 match=yes`；测试还从数据盘镜像里直接读 `/boot/installed.sig`，要求长度正好 1356 字节（64 + 1292） |
| 独立安装介质 | `boot-install-medium` 断言的顺序里包含 `VANTHEOR install: stamp signature hybrid ed25519+lms-sha256-m32-h5 verify=ok`，即安装当场就完成了双半验签 |
| 宿主回归 | `vantheor-pqsign` 10 项全通过（RFC 向量、篡改/换钥/参数集拒绝、确定性、叶子耗尽、证书链正反例），其余 crate 与 Python 5 项照旧通过 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 19 个 QEMU 场景 PASS |

范围边界：这是**自定义定长证书**（1434 字节，魔数 `VNCF`）而**不是 TLS/X.509**——没有 ASN.1/DER、
ClientHello/ServerHello 握手、密钥交换、会话加密与证书路径验证策略，也没有任何网络证书消费方，
因此不宣称 TLS 或 HTTPS。LMS 是有状态一次性签名：每把钥匙最多签 32 条消息，构建脚本按清单内容
派生「构建纪元」密钥，同一份清单重签得到相同签名、改一个字节就换钥匙并要求内核一起重建；
这意味着旧镜像上的根公钥无法验证新清单（内核与释放清单同构建，属设计取舍）。逐文件槽位仍是
Ed25519（256 B 表项放不下 1292 B 签名），后量子保障由清单里的 `volume:<路径>=<sha256>` 提供。

## 2026-12-08 HDA v1：控制器复位、CORB/RIRB 与编解码器枚举

```powershell
python tools\vantheor.py test --timeout 60
```

场景 `boot-hda` 用 `-device intel-hda -device hda-duplex,audiodev=snd1`（波形后端仍写 WAV）：

| 验收 | 实测结果 |
| --- | --- |
| 设备识别 | PCI 基类 0x04、子类 0x03，BAR0 映射后 `GCAP=0x4401`（4 个输出流、4 个输入流）：`controller gcap=0x4401 out=4 in=4 codecs=0x0001 bar0=0x81010000` |
| 复位与命令环 | 清 `GCTL.CRST` 再置位、复位 `CORBRP`/`RIRBWP` 指针、写 `CORBSIZE`/`RIRBSIZE`、`RINTCNT=0x40`（清零后计数门会挡住命令引擎），`CORBCTL`/`RIRBCTL` 只开 DMA 不开中断，全部轮询 |
| verb 往返 | `GET_PARAMETER` 经 CORB 下发、从 RIRB 取回，编解码器如实应答：`codec addr=0 vendor=0x1af4:0x0022 revision=0x00100101 nodes=1 start=1` |
| 功能组能力 | 对首个子节点（音频功能组）查询参数：`function=0x00000001 rates=0x000201fc formats=0x00000001`（bit0=PCM，含 48 kHz/44.1 kHz 基频） |
| 未实现 | `stream status=not-implemented reason=no-stream-descriptor`：没有流描述符、缓冲描述符表（BDL）、`SET_STREAM_FORMAT`/`SET_CHANNEL_STREAMID` 一类转换器配置，也没有 PCM 采集，因此不声明任何 HDA 播放或录音能力 |
| 全量回归 | 22 个 QEMU 场景 + 宿主单元测试全部 PASS；AC'97 播放场景（`boot-audio`）不受影响 |

范围边界：HDA v1 只到“控制器复位 + 命令/响应环 + 编解码器与功能组枚举”。没有音频流、混音器控件、
插孔检测、电源状态切换与多编解码器并行；8 条输出/输入流只按 `GCAP` 报告，未逐一初始化。
（v2 已补单流 PCM 播放，见本文顶部「HDA 播放通路」一节：转换器/插孔配置、两项 BDL 与 `BCIS`
完成判据都已实现；仍无流中断与音量/静音 verb。）

## 2026-12-08 GPU v3：virgl 能力探测、上下文与 3D 资源

```powershell
python tools\vantheor.py test --timeout 60
```

场景 `boot-gpu-gl` 用 `-display egl-headless,gl=on -vga none -device virtio-vga-gl` 启动：

| 验收 | 实测结果 |
| --- | --- |
| 特性协商 | 设备 offer 低字 `0x30000013` 含 bit0（`VIRTIO_GPU_F_VIRGL`），驱动按 offer 置位后再写 DRIVER_OK：`virtio common=0xc000001000 ... features=0x30000013/0x00000101 ... status=0x0f` |
| capset 查询 | `GET_CAPSET_INFO` 返回 `RESP_OK_CAPSET_INFO`：`virgl offered=1 capset=1 version=1 max_size=308`（capset 1 = virgl，308 字节） |
| 3D 上下文 | `CTX_CREATE`（debug name `vantheor`、`nlen=8`）被接受：`virgl context ctx=1 created=1`；结束时 `CTX_DESTROY`：`virgl context ctx=1 destroyed=1` |
| 3D 资源 | `RESOURCE_CREATE_3D`（target=2D texture、format=b8g8r8a8、bind=render-target\|scanout、320×200）：`virgl resource id=2 format=b8g8r8a8 bind=render-target accepted=1` |
| 2D 路径边界 | virgl 设备拒绝 2D 扫描输出（QEMU 日志 `ctrl 0x103, error 0x1203`），驱动只在非 virgl 卡上强制要求它：`scanout2d status=rejected reason=virtio-gpu refused the scanout switch`，成功行不再打印（此前的无条件 “accepted=1” 已修正） |
| 未实现 | `SUBMIT_3D` 未接入。开发中按 virgl 编码手工构造过 `CLEAR` 与 `SET_VIEWPORT_STATE` 命令流：解码长度按 payload dword 计数后可通过，但 virglrenderer 以 `EINVAL` 拒绝分发（QEMU 日志 `failed to dispatch ...: 22`），因为缺少 Mesa 级的状态对象（rasterizer/framebuffer/shader）。因此这里不声明任何 3D 绘制能力 |
| 全量回归 | `boot-gpu`（非 GL 的 `virtio-vga`）仍走完整 2D 扫描输出；21 个 QEMU 场景 + 宿主单元测试全部 PASS |

范围边界：virgl 只到“能力探测 + 上下文生命周期 + 3D 资源创建”。没有命令流提交、没有渲染、
没有 3D 转 2D 的扫描输出，也没有帧回读；`egl-headless` 下不做截屏比对（2D 截屏仍由 `boot-gpu` 覆盖）。

## 2026-12-08 网络 v3：主动 TCP 连接（客户端）

```powershell
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 主动打开 | 会话循环在服务监听端口之前先向宿主别名发起连接（QEMU 用户态网络把 `10.0.2.2:2324` 映射到宿主回环）：`tcp connect target=10.0.2.2:2324 local_port=40306 iss=1129054514 state=syn-sent` |
| 三次握手（客户端侧） | 只有收到 `SYN+ACK` 且 `ack == snd_nxt` 才建链：`tcp connected peer=10.0.2.2:2324 role=client snd_wnd=65535 rcv_wnd=4096 irs=1088001` |
| 请求与应答 | 内核发出 18 B 请求 `GET / HTTP/1.0\r\n\r\n`：`tcp client request bytes=18 sent=yes`；宿主服务端逐字节收到后回 22 B：`tcp client response bytes=22 total=22 payload="VANTHEOR-CLIENT-OK 200"`；测试同时比对宿主实际收到的请求字节 |
| 主动关闭 | `tcp client fin state=fin-wait` → `tcp client closed state=closed responses=1 bytes=22 retransmits=0`，端点随后回到监听：`tcp listen port=2323 state=resumed` |
| 被动打开未回归 | 回到监听后，宿主经 `hostfwd` 转发的连接照旧走完 `tcp syn peer=` → `tcp established` → echo → `tcp fin` → `tcp closed state=closed received=12 echoed=12 retransmits=1` |
| 失败回退（单独探针） | 宿主 2324 端口无人监听时 SYN 重发两次仍无应答：`tcp connect syn retry attempt=2/3 sent=yes` → `tcp connect status=failed attempts=3` → `tcp listen port=2323 state=resumed`，随后宿主转发连接仍能完成被动打开与回声（该路径不进常跑场景，避免测试依赖端口占用） |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 20 个 QEMU 场景 PASS |

范围边界：端点同一时刻只服务一条连接（主动连接结束后才恢复监听），没有套接字系统调用、没有
并发连接与端口复用、没有乱序重组/去重、没有拥塞控制、Nagle、SACK、时间戳与 TIME_WAIT；主机名
解析与 HTTP 语义都未实现——请求字节是固定常量，这只是一个通用 TCP 客户端，不是 HTTP 客户端。

## 2026-12-08 网络 v2：TCP 握手、窗口、重传与关闭

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 被动打开 | QEMU `-netdev user,hostfwd=tcp:127.0.0.1:HOST-:2323` 把宿主连接转发到内核监听端口：`VANTHEOR net: tcp listen port=2323 mss=1460 window=4096`；宿主连接后 `tcp syn peer=10.0.2.2:<临时端口> irs=768001 iss=<每次启动不同> state=syn-received` |
| 三次握手与窗口 | `tcp established peer=10.0.2.2:<临时端口> snd_wnd=65535 rcv_wnd=4096`；测试要求双方窗口 > 0，且 `ACK == snd_nxt` 才建链 |
| 数据与校验和 | 宿主发送 `VANTHEOR-TCP`（12 B），内核逐字节收到并回 ACK：`tcp received bytes=12 total=12 payload="VANTHEOR-TCP"`；测试把宿主实际收到的回声与发送字节逐字节比对 |
| 重传 | 受控丢包：`tcp retransmit segment=data attempt=1 reason=injected-drop bytes=12`，10 个调度节拍后 `tcp retransmit segment=data attempt=2 sent=yes bytes=12 seq=1447100727 window=65535`；宿主正是收到重发段后才回声 |
| 关闭 | 宿主关闭触发 FIN：`tcp fin peer=10.0.2.2:<临时端口> received=12 echoed=12 state=last-ack` → `tcp closed state=closed received=12 echoed=12 retransmits=1`；测试要求 `retransmits=1`，排除“多发了但没人发现” |
| 接收队列 | 中断只复制帧进 4 槽队列，解析在会话线程：`boot-net` 的 `irq ... status=ok` 与后续 TCP 行同一次启动内出现，说明两条路径并存 |
| 既有场景未回归 | 其余 17 个 QEMU 场景（含 `boot-release`、`boot-usb`、`boot-power`、`boot-gpu`、`boot-audio`、`boot-install`）全部照旧通过 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 18 个 QEMU 场景 PASS |

范围边界：TCP 只实现被动打开的单连接服务端，无主动连接、无套接字 API、无乱序重组/去重、无
拥塞控制与 Nagle、无 SACK/时间戳、无 TIME_WAIT 计时（LastAck 收 ACK 即 Closed）；重传由测试
受控丢包触发，不是随机链路丢包；仍为 IPv4 单网卡，DNS 解析未验证。

## 2026-12-08 网络 v1：IPv4 / ICMP / UDP / DHCP 与接收中断

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 链路与 ARP | `boot-net` 挂 `-device e1000,netdev=n0 -netdev user,id=n0`：`VANTHEOR net: e1000 bar=0x81040000 mac=52:54:00:12:34:56 link=up speed=1000 duplex=full`，随后 `arp request target=10.0.2.2 tx=1` → `arp reply from=10.0.2.2 mac=52:55:0a:00:02:02 status=ok`；应答 MAC 与本机不同 |
| DHCP（真实 UDP 往返） | `dhcp discover transaction=0x56174e05 udp=68->67` → `dhcp offer address=10.0.2.15 server=10.0.2.2` → `dhcp request address=10.0.2.15` → `dhcp ack address=10.0.2.15 mask=255.255.255.0 gateway=10.0.2.2 dns=10.0.2.3 server=10.0.2.2 lease=86400 state=bound`；测试断言租约地址、网关与租期 > 0 |
| IPv4 与 ICMP | `ipv4 configured address=10.0.2.15 mask=255.255.255.0 gateway=10.0.2.2 dns=10.0.2.3 source=dhcp`，源地址取自 DHCP 租约；`icmp echo id=0x5641 seq=1 target=10.0.2.2 reply=ok ttl=255 bytes=40`，只有 id/seq 匹配且校验和折叠为 `0xffff` 才算通过 |
| 接收中断 | `irq route line=11 pin=1 gsi=11 vector=45`（Interrupt Line 由 q35 固件写入，经 MADT 覆盖路由），会话入口再发一个 ping：`irq line=11 pin=1 gsi=11 vector=45 rx_irqs=1 frames=1 last=icmp icmp_type=0 icmp_seq=2 cause=0x83 status=ok`；测试要求 `rx_irqs ≥ 1`、`frames ≥ 1`、`last=icmp`、`icmp_seq=2`、`cause != 0` |
| 发送环轮转 | `driver ready tx=4 rx=4 source=dhcp`（ARP + DISCOVER + REQUEST + ICMP 各一帧），8 项发送环轮转并等待 `DD` 复用，第二个包不会被 `TDH==TDT` 卡住 |
| 既有场景未回归 | `boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`、`boot-interactive`、`boot-shell`、`boot-volume`、`boot-signature`、`boot-procs`、`boot-forks`、`boot-pipes`、`boot-usb`、`boot-power`、`boot-gpu`、`boot-audio`、`boot-install` 全部照旧通过 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 18 个 QEMU 场景 PASS |

范围边界：仍无 TCP（握手/重传/窗口）、无套接字系统调用、无 ARP 缓存表（只保存网关 MAC）、无
分片重组；UDP 的往返由 DHCP 证明，未向外网发 DNS 查询，因此不声明“域名解析可用”；中断走 PCI
INTx，无 MSI/MSI-X；单网卡、仅 IPv4。`line=11` 是 QEMU q35 实测路径，GSI 16–23 与未编程
Interrupt Line 的回退分支已实现但本轮未实测。

## 2026-12-08 Linux 兼容 L1 系统调用扩展

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| ELF 与用户态入口 | `VANTHEOR linux: ELF loaded entry=0x8000000030 segments=2 pages=2`，冒烟程序仍经真实 `SYSCALL` 进入内核 |
| 输出与分散写 | `write` 输出 `VANTHEOR linux: userland write via syscall`；`writev` 把两个 iovec 拼成 `VANTHEOR linux: writev a and b`，返回值等于 31 字节总长 |
| FS 基址（TLS） | `arch_prctl(ARCH_SET_FS)` 写入 `IA32_FS_BASE`，`ARCH_GET_FS` 回读同一地址；用户态 `mov fs:[0x20]` 写入 `0x1122_3344_5566_7788` 后读回一致；退出后内核把 FS 基址清零 |
| 堆增长 | `brk(0)` 返回 `0x8000100000`，`brk(+8192)` 返回 `0x8000102000`，新堆尾字节写入 `0xa5` 并读回，第三次 `brk(0)` 保持新值 |
| 线程 ID 清理 | `set_tid_address` 返回 1；`exit` 时内核向注册字写 0，串口汇总 `tid_cleared=1`，内核在 `run()` 内断言该写入必须发生 |
| 随机字节 | `getrandom(16)` 返回 16 且缓冲区非全零；内核汇总 `random=16`；字节取自内核熵池（`crate::entropy`，SHA-256 计数器模式 DRBG），不再是兼容层自带的 xorshift 流 |
| 汇总证据 | `VANTHEOR linux: compat verified syscalls=17 exit=0 mmap=0x8000040000 brk=0x8000102000 tid_cleared=1 random=16` |
| 断言 | `tools/vantheor.py` 要求 `syscalls >= 16`、`brk > 0x8000100000`、`tid_cleared == 1`、`random >= 16`、`exit == 0`、`mmap == 0x8000040000`；内核自身在返回前复核 brk/tid/random，任一不成立即启动失败 |
| 既有场景未回归 | 18 个 QEMU 场景全部 PASS（含 `boot-release`、`boot-debug-exit`、`boot-shell`、`boot-volume`、`boot-signature`、`boot-procs`、`boot-forks`、`boot-pipes`、`boot-usb`、`boot-net`、`boot-power`、`boot-gpu`、`boot-audio`、`boot-install`） |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 18 个 QEMU 场景 PASS |

范围边界：这些调用只由构建期嵌入的静态冒烟程序验证。本机离线工具链没有装
`x86_64-unknown-linux-*` 目标，无法产出真实的 glibc/musl 二进制，因此“外部 Linux 程序可运行”
仍未证明；动态链接器、TLS 模块、信号、线程、`/proc`、文件与 socket 系统调用不在本轮范围。
`brk` 上限 512 KiB 且不做回收；`getrandom` 是可复现的伪随机；`writev` 单次最多 8 段、累计 256 字节。

## 2026-12-08 终端多方言命令解析

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 解析表单元测试 | `crates/shellcmd` 8 个用例（`cargo test -p vantheor-shellcmd`）：POSIX 的 `ls`、CMD 的 `dir`、原生 `:lie`/`列` 解析到同一条 `ls`；`dir /w` 翻译成 `-l`；`ls -a`、`dir /q` 被拒为 `FLAG NOT IMPLEMENTED`；`type /etc/motd` 的斜杠路径不会被当成 CMD 开关；表内无重复拼写 |
| 终端实机（`boot-shell`） | 依次键入 11 条命令，全部由真实 PS/2 键盘中断进入会话：`ls` 与 `dir` 回复完全一致（`etc/ readme.txt apps/ home/`）、`cat /etc/motd` 与 `type /etc/motd` 回复一致（`VANTHEOR OS ramfs working tree`）、`ls -l` 与 `dir /w` 回复一致且与 `ls` 不同（`readme.txt:58`）、`ver` 与 `:ming` 都是 `VANTHEOR 0.8 X86_64`、`:lie` 等于 `ls`、`dir /q` 得到 `FLAG NOT IMPLEMENTED`、`cls` 无输出 |
| 替换可审计 | 每次方言替换都打印一行串口证据：`VANTHEOR cli: cmd dir->ls`、`cmd type->cat`、`cmd ver->uname`、`cmd cls->clear`、`native :ming->uname`、`native :lie->ls`（共 6 条，测试断言集合包含这些） |
| 既有场景未回归 | `boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`、`boot-interactive`、`boot-volume`、`boot-signature`、`boot-procs`、`boot-forks`、`boot-pipes`、`boot-usb`、`boot-net`、`boot-power`、`boot-gpu`、`boot-audio`、`boot-install` 全部照旧通过 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试（含 `vantheor-shellcmd` 8 例）+ `selfhost 固定点成立` + 18 个 QEMU 场景（新增 `boot-shell`）PASS |

范围边界：中文命令名（`列`/`读`/`存`/…）已在解析表里，但 PS/2 与 USB HID 键盘只能产生 ASCII
扫描码，没有输入法就无法键入汉字，所以本轮的可键入形式是 `:` 加拼音（`:lie`/`:du`/`:cun`/…），
两者解析到同一条命令；开关只做白名单翻译（`/w`→`-l`），表外开关一律 `FLAG NOT IMPLEMENTED`，
不猜测语义；`copy`/`move`/`del`、`free -m`、`ps aux` 这类没有实现的命令或参数不会凭空成功，
仍是未知命令或未支持开关。

## 2026-12-08 网络、GPU、音频、电源与安装器

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 网络（e1000） | `boot-net` 挂 `-device e1000`：`VANTHEOR hw: pci devices=7 storage=2 usb=0 network=1 audio=0 display=1`、`VANTHEOR net: e1000 bar=0x81040000 mac=52:54:00:12:34:56 link=up speed=1000 duplex=full`，随后真实发出并收到 ARP：`arp request target=10.0.2.2 tx=1`、`arp reply from=10.0.2.2 mac=52:55:0a:00:02:02 status=ok`、`driver ready tx=1 rx=1`；应答 MAC 与网关不同，说明不是把本地回环当成功 |
| GPU（virtio-gpu） | `boot-gpu` 挂 `-vga none -device virtio-vga`：`VANTHEOR gpu: virtio common=0xc000001000 notify=0xc000003000 queue=0 features=0x30000002/0x00000101 scanouts=1 status=0x0f`（`status` 低 4 位为 `ACKNOWLEDGE\|DRIVER\|DRIVER_OK\|FEATURES_OK`，高字 bit0 即 `VIRTIO_F_VERSION_1`）、`scanout0=1280x800 enabled=1 response=0x1101`、`scanout set=320x200 resource=1 accepted=1 format=b8g8r8x8`、`msix vector=46 table=0x80812000 entry=0`、`driver ready commands=7`；会话入口的 `msix vector=46 irqs=1 status=ok` 证明 control 队列的 MSI-X 消息真的进了 IDT（向量 46，读 ISR 后 EOI）。扫描输出由宿主机复核：测试在 `session: ready` 后让 QEMU monitor 写 `screendump`，解析 P6 PPM 得到 320×200，逐点断言 `(R,G,B)=(0x40, y&0xff, x&0xff)` 与内核写入的后备存储一致（`build/boot-gpu.ppm` 留档） |
| 音频（AC'97） | `boot-audio` 挂 `-device AC97` 与 `-audiodev wav,id=snd0,path=audio.wav`：`VANTHEOR audio: ac97 mixer=0x6000 bus=0x6400 vendor=0x8384:0x7600 rate=48000`、`playback rate=48000 readback=48000 ... civ=1 picb=0 status=0x000f`、`playback rate=16000 readback=16000 ... civ=1 picb=0`（同一段 4800 帧缓冲的 TSC 耗时比值稳定在 3 倍上下——两次全量回归分别为 3.03 与 3.38，与 48000/16000 的理论 3.0 一致，证明 DAC 速率寄存器真的决定取样消耗）、`stream bdl=0x.. bytes=19200 civ=1 picb=0 status=0x000f`、`capture bdl=0x.. bytes=19200 civ=0 picb=4800 status=0x0000 peak=0 nonzero=0 completed=0` 与 `capture host_input=none reason=no-backend-input-voice`（PCM-in 通道已编程并启动，但宿主无采集源：`wav` 后端 `max_voices_in=0`，本机 DirectSound 也无采集设备）、`driver ready played=19200 captured=0 rates=2`；宿主 `build/boot-audio.wav` 为立体声 16 位、峰值 8000、172 次过零的真实 440 Hz 方波 |
| 电源（ACPI S5） | `boot-power` 用 monitor `system_powerdown` 触发真实电源键：`VANTHEOR power: sci gsi=9 vector=66`、`acpi pm1a event=0x0600 control=0x0604 sci=9 status=0x0001 pwrbtn=enabled s5=0 source=dsdt`、`sci status=0x0100`、`acpi event pwrbtn`、`shutdown s5 control=0x0001 target=0x2001`，QEMU 以状态 0 退出；测试断言 `source=dsdt` 且 `SLP_TYP/SLP_EN` 位与解析出的 `_S5` 一致 |
| 安装器 | `boot-install` 在 8 MiB 空盘上启动后执行终端命令 `install`：`VANTHEOR install: files=9 installed=0 verified=9 bytes=47991 digest=f3b8972d…`（启动期已装机，安装器判定磁盘完整）、`VANTHEOR install: stamp path="/boot/installed" bytes=111 digest=f3b8972d… match=yes`；`install repair` 重写全部载荷并得到同一条摘要（`installed=9`），终端应答 `INSTALL 9/9 SHA=f3b8972dc98efd3d` |
| 安装记录可离线核对 | 测试把数据盘镜像取回宿主，按 Vantheor FS 元数据解析出 `/boot/installed` 的 111 字节，断言它形如 `vantheor-install-1 files=9 bytes=…` 且含有串口打印的同一 64 位摘要——摘要不是自证，而是宿主持有原始镜像独立读出的 |
| 安装后启动 | 第二次启动：`VANTHEOR install: verified digest=f3b8972d… files=9 match=yes`，`VANTHEOR volume: mounted=1 loaded=4 seeded=0 … signed=9 verified=9 rejected=0`，且不出现 `VANTHEOR persist: formatted` |
| 独立安装介质 | `boot-install-medium` 用 `write_image(..., installer=True)` 生成 `build/vantheor-install.img`（ESP 内含 `\VANTHEOR\SETUP`），只挂这块介质 + 一块空白数据盘启动：`VANTHEOR loader: medium=installer marker=yes`、`VANTHEOR install: medium=installer auto=yes`、`VANTHEOR install: files=9 installed=0 verified=9 bytes=47991 digest=f3b8972d…`、`stamp path="/boot/installed" … match=yes`（`installed=0`：persist 初始化已种入同一批签名载荷，安装步骤逐项校验后无需重写），测试随后从数据盘读回 `/boot/installed` 核对摘要；并断言普通发行镜像不出现安装器标记 |
| 电源重启与 S3 | `boot-power-cycle` 不限 `-no-reboot`：终端 `reboot` 后 `VANTHEOR power: reboot source=acpi port=0x0cf9 value=0x0f`，串口出现第二次 `VANTHEOR loader: UEFI`（断言恰好两次启动）；`VANTHEOR power: states s3=1 s3_source=dsdt s5=0 reset=0x0cf9:0x0f` 说明 `_S3`/`_S5` 都取自 DSDT；终端 `suspend` 先输出 `VANTHEOR power: resume armed vector=0x0800:0x0000 facs=0x… length=64 cr0=0x… cr3=0x100000 entry=0x…`，再写 `target=0x2401`（SLP_TYP=1、SLP_EN），monitor `info status` 报 `VM status: paused (suspended)` |
| S3 唤醒续跑 | `system_wakeup` 后 monitor 回到 `running`，串口出现 `VANTHEOR power: resumed reason=s3 vector=0x0800:0x0000 cr0=0x… cr3=0x100000 cr4=0x668`、`resumed descriptors=gdt tss idt`、`resumed timer hz=100`、`resumed input config=0x43`、`resumed session=interactive`；测试随后键入 `echo resumed`，会话应答 `command="echo resumed" reply="resumed" commands=20`。断言：armed 与 resumed 的 `vector`/`cr3` 相同（唤醒后跑的就是睡眠前的页表）、启动次数仍为 2（没有冷重启冒充续跑）、唤醒后至少一条命令被执行 |
| 既有场景未回归 | `boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`、`boot-interactive`、`boot-volume`、`boot-signature`、`boot-procs`、`boot-forks`、`boot-pipes`、`boot-usb` 全部照旧通过 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 19 个 QEMU 场景（含 `boot-net`、`boot-power`、`boot-power-cycle`、`boot-gpu`、`boot-audio`、`boot-install`、`boot-install-medium`）PASS |

范围边界：网络当时只有单网卡的 ARP 往返（随后已扩展为 IPv4/ICMP/UDP/DHCP 与接收中断，见上节；
TCP 亦已补齐）；GPU 走 control virtqueue（`GET_DISPLAY_INFO`/`RESOURCE_CREATE_2D`/
`ATTACH_BACKING`/`TRANSFER_TO_HOST_2D`/`SET_SCANOUT`/`RESOURCE_FLUSH`）并用 MSI-X 向量 46
接收完成通知，扫描输出已由 monitor 截图逐像素复核；桌面仍由 CPU 写 GOP 线性帧缓冲，
无 3D/virgl（本机 QEMU 有 `virtio-vga-gl` 但 virgl 的 capset/context/submit 未实现，也不宣称）。
`GET_DISPLAY_INFO` 的矩形是设备配置的输出尺寸（1280x800），不是扫描矩形，不能当证明。音频播放与
采样率切换已实测（48 kHz/16 kHz 的 TSC 比值 3.03）；录音通路已编程并启动 PCM-in，但本机没有
采集源（`wav` 后端 `max_voices_in=0`、DirectSound 无采集设备），因此没有录音样本；仍靠 CIV/PICB
轮询而非中断，HDA 侧已有单流播放（`BCIS` 轮询、无流中断、无音量控件、无采集）；电源有 S5 关机、FADT 复位寄存器重启（终端 `reboot`，实测真重启）与
S3 睡眠/唤醒续跑（`hw/resume.rs` 的低内存 trampoline + FACS 唤醒向量；唤醒后重建 CPU/中断状态并
继续应答命令，但不保存设备与内存快照，设备依赖固件 S3 脚本），电池与热区未实现（QEMU q35 没有
ACPI0003 电池，`_TMP` 是 AML 方法）；
安装器可产出独立介质 `build/vantheor-install.img`（`\VANTHEOR\SETUP` 标记 → 启动即自动安装并逐项
验签），但 `/boot/installed` 仍是摘要记录、无密码学签名，也没有签名更新与恢复分区。

## 2026-12-08 卷目录层级与每文件 Ed25519 签名

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 磁盘布局 | Vantheor FS 升到 `VERSION=3`：元数据块 17 扇区、每表项 256 B（路径 64 B + 长度 + CRC-32 + 载荷 LBA + 64 B 签名）；`crates/vantheorfs` 12 项宿主测试全通过，新增「层级路径与父路径推导」与「签名绑定路径与载荷」两项 |
| 目录层级 | 首次启动逐文件打印绝对路径，`/boot`、`/apps`、`/home` 是真实层级而非扁平 `A_`/`H_` 名字：`VANTHEOR volume: file path="/boot/state" bytes=32 lba=34 signed=0`、`VANTHEOR volume: file path="/apps/worker" bytes=8560 lba=194 signed=1` |
| 装机与验签 | `VANTHEOR volume: mounted=1 loaded=4 seeded=9 nodes=10 signed=9 verified=9 rejected=0`：4 个爻言样例与 5 个原生程序第一次启动装机到盘，`/apps` 的 9 个文件逐个通过 Ed25519 验签，并与后量子签名清单里的摘要比对（`VANTHEOR volume: pq anchors=9 source=release-certificate`） |
| 跨重启 | 第二次启动 `seeded=0`，用户文件以真实路径出现在卷里：`VANTHEOR volume: file path="/home/note" bytes=5 lba=354 signed=0`，两次 `cat note` 应答一致，且没有再出现 `VANTHEOR persist: formatted` |
| 篡改检测 | 新增 `boot-signature`：先取 `/apps/echo` 的 `lba=226`，改载荷一个字节后**重算载荷 CRC 与元数据块校验和**（即 CRC 层也已经对得上），第二次启动输出 `VANTHEOR volume: rejected path="/apps/echo" reason=signature`，汇总为 `mounted=1 loaded=4 seeded=0 nodes=10 signed=9 verified=8 rejected=1` 与 `pq anchors=8 source=release-certificate`，内核照常走到 `VANTHEOR session: ready` |
| 既有场景未回归 | `boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`、`boot-interactive`、`boot-volume`、`boot-signature`、`boot-procs`、`boot-forks`、`boot-pipes`、`boot-usb` 全部通过；`run`/`exec` 改走验签读取后，`boot-procs`/`boot-forks`/`boot-pipes` 的装载与回收计数未变 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 12 个 QEMU 场景（新增 `boot-signature`）PASS |

范围边界：卷最多 32 个文件、单文件 16 KiB、路径 64 B；目录由路径前缀推导，没有独立目录表项，
也没有硬链接、权限位和属主；`/home` 是用户数据，只做 CRC 校验、不签名（运行期写 `/apps`
只落 ramfs 不落盘）；签名密钥是发行 Ed25519 密钥（优先 `tools/keys/release/`，缺失时回退
`tools/keys/dev_ed25519.seed`；`new_release.py --rotate` 可轮换，但仍无 HSM 封装与吊销）；后量子保障来自发布清单摘要而非表项（见上文「后量子签名与证书链」）；`VERSION=2` 的旧盘
会被判为 `Corrupt` 并降级为内存态启动，需要重新格式化。

## 2026-12-08 xHCI 与 USB HID 真实输入

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 控制器探测 | PCI 里按 class/subclass/prog-if（0x0c/0x03/0x30）选中 xHCI，BAR0 用写全 1 回读真实大小后逐页 `map_mmio_page`：`VANTHEOR hw: xhci bar=0xc000004000 caplen=0x40 version=0x0100 slots=64 ports=8 context=32`（QEMU `qemu-xhci`，8 口、零上下文 32 B） |
| 复位与端口 | USBCMD 停机→HCRST→等 CNR 清零，随后写 DCBAAP / MaxSlotsEn / CRCR(RCS=1) / ERSTSZ=1 / ERSTBA / ERDP，最后 `RS=1`；端口置 PP 后 `PR`，等 `PRC` 再清变化位：`VANTHEOR usb: port=5 speed=3 reset=ok`（QEMU 把 USB2 口编在 5 号，高速=3） |
| 枚举 | `ENABLE SLOT` → `ADDRESS DEVICE`（输入上下文含槽与 EP0，dequeue 指向控制环，DCS=1）→ 真实读描述符：`VANTHEOR usb: device slot=1 vid=0x0627 pid=0x0001 mps=64 class=0x00`、`VANTHEOR usb: interface=0 protocol=1 endpoint=0x81 packet=8 interval=7` |
| HID 引导协议 | `SET_CONFIGURATION(1)`、`SET_PROTOCOL(0)`、`SET_IDLE(0)`，再用 `CONFIGURE ENDPOINT` 把 DCI 3（EP1 IN）指向报告环并入队一个 Normal TRB：`VANTHEOR usb: hid ready slot=1 kind=keyboard endpoint=0x81 report=8` |
| 真实按键 | `boot-usb` 用 `-machine q35,accel=tcg,i8042=off -device qemu-xhci -device usb-kbd` 启动，**机器上没有 PS/2 控制器**（`VANTHEOR input: i8042 status=0xff online=false`、`VANTHEOR input: irq unavailable reason=i8042 offline`），monitor 的 `sendkey` 只能走 USB 键盘 |
| HID 报告到按键 | 事件环轮询收到传输事件后解析 8 字节引导报告，按下沿转成扫描码并入同一输入队列：`VANTHEOR usb: key usage=0x09 scancode=0x21 shift=0 reports=1`（f）、`0x15→0x13`（r）、`0x08→0x12`（e）、`0x08→0x12`、`0x28→0x1c`（Enter） |
| 会话驱动 | `VANTHEOR session: command="free" reply="HEAP USED=48 FREE=16336 FRAMES=51894" commands=19 events=5 frames=18 key_irqs=0 mouse_irqs=0`：命令由 USB 键击拼出并执行，而 `key_irqs=0` 证明没有走 PS/2 |
| 鼠标引导协议 | 同一驱动也支持协议 2：`-device usb-mouse` 下 `VANTHEOR usb: hid ready slot=1 kind=mouse endpoint=0x81 report=4`，`mouse_move 60 20` 后 `VANTHEOR usb: pointer x=612 y=243 buttons=0 reports=1`（指针从 552,263 真实位移） |
| 既有场景未回归 | `boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`、`boot-interactive`（PS/2 的 `key_irqs=10`、`mouse_irqs=4` 仍增长）、`boot-volume`、`boot-procs`、`boot-forks`、`boot-pipes` 全部照旧 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 11 个 QEMU 场景（新增 `boot-usb`）PASS |

范围边界：xHCI 只做一个控制器、一个槽、一个 HID 接口；事件环由会话循环**轮询**，未启用 MSI-X/INTx，
所以 USB 键击的最坏延迟是一个定时器 tick；没有等时/批量端点、没有 HID 报告描述符解析（只认引导协议
键盘 1 / 鼠标 2）、没有热插拔后重枚举、没有 hub 与多级拓扑。`boot-usb` 只覆盖键盘；鼠标路径用一次性
手工探针验证（见上表），尚未进入自动回归。

## 2026-12-08 管道与写时复制

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 管道创建与描述符 | `run pipe` 拉起 pid=1：`VANTHEOR proc: pipe pid=1 read=2 write=3 pipe=0`（fd 0/1 预留给 stdin 与控制台），随后 `fork parent=1 child=2 root=0x1a9000`；`fork` 复制的描述符让端点计数 +1，子进程 `close pid=2 fd=2` 与父进程 `close pid=1 fd=3` 各关一端 |
| 阻塞读 | 父进程先 `close` 写端再读，管道为空且仍有写端，于是 `VANTHEOR proc: pipe block pid=1 pipe=0 write=0` 存帧进 `Blocked`；子进程 `sleep` 两个 tick 后 `pipe write pid=2 pipe=0 bytes=31`，`wake_pipe` 把父进程置回 `Ready` |
| 延迟完成 | 传输在父进程下一次被派发、`activate_root(父进程根)` 之后才落地：`pipe read pid=1 pipe=0 bytes=31`，父进程随即把读到的一行写控制台，串口出现 `pipe payload: hello from child`。若管道状态又被改变，进程保持原帧继续阻塞，程序看不到伪结果 |
| EOF 与关闭 | `close pid=2 fd=3` 后写端归零，父进程第二次读得到 0 字节：`VANTHEOR proc: pipe eof pid=1 pipe=0`，用户态打印 `pipe parent read eof`；`wait` 取回子进程状态 3，父进程 `exit pid=1 status=0`，退出行新增 `pipes=3`（真实传输计数） |
| 写时复制 | `fork` 不再深拷贝：两条 `VANTHEOR memory: cow page=0x800001fff8 shared=0x1a7000 private=0x1ad000 free=51952 faults=1 pid=1` / `... page=0x800001ffb0 ... private=0x1ae000 faults=2 pid=2` 说明父与子各自把共享栈页分裂成**不同**私有帧；父进程那次是内核替它写用户缓冲（`CR0.WP`）触发的，和用户态写走同一条 `#PF` 路径 |
| 帧回收与引用计数 | `reclaim pid=2 frames=9 free=51957 reason=wait`（子进程被 `wait` 收尸）后 `reclaim pid=1 frames=9 free=51966 reason=exit`：差值正好等于父进程地址空间的 9 个帧，证明共享页在子进程销毁时只做引用计数 −1、不提前释放，最后一个映射者退出时才归还 |
| 既有场景未回归 | `boot-forks` 的四次回收 `frames=8`、空闲帧数「基线 ↔ 基线−8」往返、`free[3] == max(free)` 仍全部成立（COW 下父子各分到一个私有栈页，帧数与深拷贝时代相同）；`boot-procs`、`boot-volume`（首次 `seeded=9`，4 个爻言样例 + 5 个原生程序）继续通过 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 10 个 QEMU 场景（`boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`、`boot-interactive`、`boot-volume`、`boot-procs`、`boot-forks`、`boot-pipes`）PASS |

范围边界：仍是单核 BSP，无 SMP；共享内存只有 fork 的写时复制页，没有显式共享段映射；管道是内核内固定 4 槽 × 512 B 环形缓冲，没有命名管道、`select` 或用户态管道对象；`exec` 只接受 `/apps` 下的扁平文件名且不带参数；输入仅 PS/2（i8042），USB HID 未接入；数据卷仍是扁平命名、无目录层级、无签名，ramfs 单文件上限 4 KiB，8 KiB 级原生程序只驻留卷上。

## 2026-12-08 进程生命周期：fork / wait / exec 与地址空间回收

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 进程表扩容 | `MAX_PROCS` 4 → 8；槽位增加 `ppid`、`wait_for`（`SLEEP_WAIT` 与 `wait` 区分）、`retired`（`exec` 换下的旧地址空间）；启动自检与页表审计输出未变 |
| fork | `run fork` 拉起 pid=1，程序调用系统调用 5：`VANTHEOR proc: fork parent=1 child=2 root=0x1a8000`，父进程 `start ... root=0x1a0000` 与子进程 root 不同（`clone_user_root` 为 PDPT/PD/PT 与每个叶子都分配新帧并复制 4 KiB）；子进程打印 `fork child running` 后 `exit pid=2 status=5 reaped=1`，父进程 `fork parent waiting` → `fork parent reaped child` → `exit pid=1 status=0` |
| wait | `reaped=1` 表示子进程退出时父进程正阻塞在 `wait`：`finish()` 把状态码直接写进父进程保存的 trap 帧、置 `Ready`，父进程恢复后拿到 5 并断言通过（错误分支会以 4 退出，未出现） |
| exec | `run exec` 拉起 pid=3，程序调用系统调用 7 装载 `echo`：`VANTHEOR proc: exec pid=3 name=echo root=0x1a8000 previous=0x1a0000`，随后输出 `echo here and leaving` 与 `exit pid=3 status=3`——同一 pid 换成新映像，`exec failed` 分支没有出现 |
| 地址空间回收 | 四次回收：`reclaim pid=2 frames=8 free=52217 reason=exit`（子进程）、`reclaim pid=1 frames=8 free=52225 reason=exit`（父进程）、`reclaim pid=3 frames=8 free=52217 reason=exec`（旧映像）、`reclaim pid=3 frames=8 free=52225 reason=exit`；空闲帧数只在「基线」与「基线 − 8」之间往返，最终回到 52225，说明 `destroy_user_space` 逐级归还了叶子页与 PT/PD/PDPT/根表帧，没有泄漏 |
| 可写数据卷 | 首次启动 `VANTHEOR volume: mounted=1 loaded=4 seeded=8 nodes=10`（4 个爻言样例 + 4 个原生程序装机），重启后 `mounted=1 loaded=5 seeded=0 nodes=11`，`cat note` 仍为 `hello` |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 9 个 QEMU 场景（`boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`、`boot-interactive`、`boot-volume`、`boot-procs`、`boot-forks`）PASS |

范围边界：仍然是单核 BSP 上的协作 + 定时抢占，没有 SMP；`fork` 是整份复制而不是写时复制，没有共享内存与管道；`exec` 只接受 `/apps` 下的扁平文件名，不能传参数或环境；程序只从数据卷装载；输入仅 PS/2（i8042），USB HID 尚未接入；数据卷仍是扁平命名（`A_`/`H_` 前缀）、无目录层级、无签名，ramfs 单文件上限 4 KiB，因此 8 KiB 级的原生可执行文件只驻留卷上、不进工作树。

## 2026-12-08 常驻会话、IOAPIC 真实输入、进程调度与可写卷验收

```powershell
python tools\vantheor.py build
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 常驻会话 | 自检跑完后不再停机：串口打印 `VANTHEOR kernel: session timer hz=100` 后进入 `session::run`，输出 `VANTHEOR session: ready keyboard_irqs=0 mouse_irqs=0 pic_masked=1`。`boot-debug-exit` 仍以 `qemu-test-exit` 特性在会话入口写 `0xf4` 退出，退出码保持 `QEMU_SUCCESS=33`，回归的确定性终止未被破坏 |
| 中断路由 | `VANTHEOR hw: ioapic id=0 entries=23 cpus=1 pic=0xff,0xff key=1:33 mouse=12:44`：MADT 有 5 条 GSI 覆盖（含 IRQ0→GSI2）、8259 主从均被写 `0xff`、IRQ1→向量 33、IRQ12→向量 44，重定向项在解除屏蔽后回读校验。`VANTHEOR input: irq enabled controller=0x47 key=33 mouse=44` |
| 真实键盘/鼠标 | 新场景 `boot-interactive` 用 QEMU monitor `sendkey` 逐个按键（不是脚本注入事件）执行 `free`、`ls`：`command="free" reply="HEAP USED=48 FREE=16336 FRAMES=52214" ... key_irqs=10 mouse_irqs=1`、`command="ls" reply="etc/ readme.txt apps/ home/ " ... key_irqs=16 mouse_irqs=4 pointer=336,479`，指针坐标随鼠标中断真实改变 |
| 进程调度 | 新场景 `boot-procs`：`run worker` → `VANTHEOR proc: start pid=1 name=worker root=0x1a0000`，`worker step 1` 后 `sleep`；`run echo` → `start pid=2 ... root=0x1a8000`（**不同地址空间**），`echo here and leaving` 后 `exit pid=2 status=3`；此时 `ps` 仍列出 `PROCS 1 worker sleep`，证明两个进程真并发；300 tick 后 `worker step 2`、`step 3`、`exit pid=1 status=7`。`switches=3` 为 ring 3 定时抢占次数 |
| 可写数据卷 | 新场景 `boot-volume` 两次启动同一张 8 MiB 数据盘：首次 `VANTHEOR volume: mounted=1 loaded=4 seeded=6 nodes=10`（4 个爻言样例 + 2 个原生程序装机）、`save note hello` → `SAVED /home/note BYTES=5 DISK=YES`、`cat note` → `hello`；重启后不再 `formatted`、`mounted=1 loaded=5 seeded=0 nodes=11`（样例与程序已存在，只回读），`cat note` 仍为 `hello`，两次应答逐字节相同 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 全部通过：宿主单元测试 + `selfhost 固定点成立` + 8 个 QEMU 场景（`boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`、`boot-interactive`、`boot-volume`、`boot-procs`）PASS |
| 本轮修复 | ① 会话定时器被浸泡测试 `apic::stop()` 关掉后未恢复，导致 `sleep` 永不唤醒 → 新增 `apic::restart()` 在会话前重装周期；② AHCI 命令头 DW0 `W` 位写反（读命令被当作主机→设备写），QEMU 因此把主机缓冲的零写回盘，`IDENTIFY` 全 0 → 读命令必须清该位；③ MADT 条目从偏移 44 开始而非 36（36..39 是 LAPIC 地址、40..43 是 flags），否则 `cpus=0/ioapic=None`；④ 不同权限段混在同一页会让后写映射覆盖 R+X，触发取指 NX → 用户链接脚本各段 `ALIGN(4096)`；⑤ `save` 在持有 `STATE` 锁时再次取同一把不可重入的 `IrqLock` 导致死锁 → 文件列表刷新移到批次末尾 |

范围边界：会话主循环是单核 BSP 上的协作 + 定时抢占，没有 SMP、没有 `fork`/`exec`/管道、没有进程间内存回收；进程表 4 槽，程序只从数据卷以只读方式装载；输入仅 PS/2（i8042），USB HID 尚未接入；数据卷仍是扁平命名（`A_`/`H_` 前缀）、无目录层级、无签名，且 ramfs 单文件上限 4 KiB，因此超过该上限的原生可执行文件只驻留卷上、不进工作树。

## 2026-12-08 爻言 M2：机器层、机器码后端与原生 ELF 启动验收

```powershell
cargo test -p vantheor-yaoyan --target x86_64-pc-windows-gnu --offline
target\x86_64-pc-windows-gnu\debug\yaoc.exe 原生 lang\examples\原生.爻文 build\yaoyan-native.爻像
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 63 项通过（新增 8 项）：机器层内建在无机器层宿主上逐项报中文错误、宽度与端口范围校验、负地址拒绝；机器码后端对文字/清单/物/错误值明确报“机器后端暂不支持”；ELF 头/程序头/入口桩/代码段逐字节校验；5 项 `native` 项把生成的机器码拷进 `VirtualAlloc` 的 RWX 页后真实调用 |
| 真实执行 | `native_code_loops_adds_and_calls_tasks` 得 55、`native_code_computes_arithmetic_and_bitwise_results` 得 56、`native_code_recurses_through_its_own_task` 得 120（递归）、`native_code_writes_real_memory` 用 `写内存` 写真实页并回读 7；`native_code_reports_failures_before_writing_bytes` 确认不支持的类型在写出任何字节前就报错 |
| 原生映像 | `yaoc 原生 lang\examples\原生.爻文 build\yaoyan-native.爻像` 输出 `字节=4959 机器码=854 全局=4`；入口桩 9 字节为 `E8 rel32`（调程序入口）＋`FA F4 EB FD`（关中断、停机、跳回），两个 PT_LOAD：代码段 flags 5（R+X，offset 0），全局段 flags 6（R+W，filesz 0、memsz = 全局×8） |
| QEMU 原生启动 | 新场景 `boot-yaoyan-native`：本机 UEFI 引导器读 `KERNEL.ELF` 后直接跳到机器码入口，串口输出 `YY-NATIVE` 与循环累加结果 `7`，再由 `写端口 二百四十四 、 十六 、 四` 触发 QEMU 调试退出（`QEMU_SUCCESS=33`）。串口记录：`VANTHEOR loader: entry=0x0000000002001000 image_end=0x0000000002011000` → `ExitBootServices OK` → `YY-NATIVE` → `7`，全程没有内核行，证明这是爻言程序而不是解释器运行在已有内核上 |
| 机器层内建 | `读内存`(0x3e) `写内存`(0x3f) `读端口`(0x40) `写端口`(0x41) `开中断`(0x42) `关中断`(0x43) `装中断表`(0x44) `停机`(0x45)；`Host` 的机器层方法默认返回中文错误，内核 `KernelHost` 用 `read_volatile`/`write_volatile`、`in`/`out`、`sti`/`cli`、`lidt`、`hlt` 真实实现 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 通过：宿主 63 项 + `selfhost 固定点成立 字节=17115 函数=65 常量=142` + 5 个 QEMU 场景（`boot-release`、`boot-debug-exit`、`boot-missing-kernel`、`boot-invalid-elf`、`boot-yaoyan-native`）PASS |

范围边界：机器码后端只覆盖整数运算、比较、位运算、分支、循环、做法调用（含递归）、模块全局量与机器层内建；文本、清单、物、错误值与 `未定` 需要裸机运行时，后端遇到即报错而不是近似生成。机器码里的除零遵循 CPU `#DE` 语义，没有 VM 的中文错误信息，也没有 `试`/`失` 捕获（处理器安装是 VM 层机制）。原生映像按本机引导器约定链接在 `0x02000000`，只使用代码段与全局段，没有重定位与动态装载。

## 2026-12-08 爻言 M1d：跨模块物、可捕获运行期错误与自举扩词验收

```powershell
cargo test -p vantheor-yaoyan --target x86_64-pc-windows-gnu --offline
target\x86_64-pc-windows-gnu\debug\yaoc.exe 自举 lang\selfhost\compiler.爻文 lang\examples\words.爻文
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 55 项通过（新增 8 项）：外传的物可跨模块造、未外传的物不可跨模块造、未导入的别名不可造、跨模块物照样校验字段名与顺序、`试`/`失` 接住除零、正文顺利时不进 `失` 段、做法里冒出的失败冒泡到调用方的 `试`、`失` 段里的失败交给外层 `试`、没有 `试` 时错误仍中止程序 |
| 跨模块物 | `外传 物 点 有 横 、 纵 。` 之后，别的书用 `造 形 之 点 ， 横 三 ， 纵 四` 造出 `点〔横 三、纵 四〕`；未 `外传` 时报“模块 `形` 没有公开物 `点`”，别名不存在时报“`形` 不是已导入的模块” |
| 可捕获错误 | `试 ： … 倘若 失 以 因 ： … 至此 。` 把正文里任何一步失败（除零、越界、类型不符、做法里冒上来的失败）转到 `失` 段，并把原因包成错误值存进 `因`；`因` 可用 `是错`/`错因` 查看，条件里视为不成立；恢复时操作数栈与调用栈帧回退到 `试` 开始处 |
| 不可捕获 | 超过 2,000,000 步上限、超过 128 层调用仍然中止；`答`/`退出`/`止` 是正常结束，不经 `失` 段 |
| 反汇编 | 新助记为 `设护`/`撤护`，`设护 42 ， 1` 按十进制打印捕获目标与接收槽 |
| 自举固定点 | 第一级 函数=65 常量=142 代码=14232 字节 → 第二级 17115 字节 → `固定点成立 字节=17115 函数=65 常量=142`；`words.爻文` 7 行输出与宿主一致 |
| 自举词表 | 自举编译器已认识 `位与 位或 位异或 左移 右移 位非`（优先级与宿主一致：或<且<位或<位异或<位与<等于<比较<移位<加减<乘除<一元）与内建 `新建缓冲 追加字节 取字节项 存字节 缓冲转文 错误 是错 错因`；仍不含 `外传`/`取`/`物`/`造`/`试` |
| CLI 冒烟 | `yaoc 运行` 的 `试`/`失` 样例输出 `接住：除零` 与 `继续`（19 步、状态 0）；`yaoc 反汇编` 出现 `设护 63 ， 0`、`撤护`、`跳 77` |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 通过，4 个 QEMU 场景 PASS |

范围边界：物可以跨模块，但只有 `外传 物` 的声明才可见，字段名、顺序、个数仍在编译期校验（字段查找本身仍在运行期按名字进行，没有静态类型检查）。运行期错误可以被 `试` 接住，但接住的是**值**：没有抛出/捕获的异常语义、没有栈展开的可观察副作用、错误不参与算术；`试` 正文之外的失败仍然直接中止。`试` 目前不返回值、不重新抛出。内核、引导器与 ring 3 在此轮仍为 Rust（爻言当时没有指针、结构体内存布局、中断/MMIO 与机器码生成能力；M2 已补上机器层与机器码，见上方条目）。

## 2026-12-08 爻言 M1b/M1c：记录与错误值验收

```powershell
cargo test -p vantheor-yaoyan --target x86_64-pc-windows-gnu --offline
target\x86_64-pc-windows-gnu\debug\yaoc.exe 自举 lang\selfhost\compiler.爻文 lang\examples\words.爻文
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 47 项通过（新增 6 项）：记录字段取/改/跨做法共享/结构相等/打印、造物时的字段与类型校验、错误值构造与检查、错误值误用报错 |
| 记录 | `物 点 有 横 、 纵 。` 声明，`造 点 ， 横 三 ， 纵 四` 按声明顺序构造；`甲 之 横` 取字段，`改 甲 之 横 为 五 。` 改字段，做法内改字段后调用方可见；`言 甲` 打印 `点〔横 五、纵 四〕`；`甲 等于 造 点 ， 横 五 ， 纵 四` 为 `一` |
| 记录校验 | 未声明的物（“没有叫 `圆` 的物”）、字段错位、少写字段（“2 个字段”）、字段重名都在编译期报中文错误；对非记录取/存字段在运行期报“`之` 左边需要记录，实际是 整数” |
| 错误值 | 做法 `答 以 以 「不是偶数」 问 错误 。` 把失败当值返回；调用方用 `以 结果 问 是错` 分支、`以 结果 问 错因` 取原因；`言 结果` 打印 `错误〔不是偶数〕`；`是错` 对任意值返回 `零`/`一`，`错误` 只收文本、`错因` 只收错误值 |
| 反汇编 | 新助记为 `造物 取物 存物 造错 是错 错因`；`造物 2 ， 「点」 ， 2` 与 `存物 3 ， 「纵」` 按常量下标与十进制操作数打印 |
| 自举固定点 | 仍为 `固定点成立 字节=15571 函数=61 常量=116`，`words.爻文` 7 行输出不变 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 通过，4 个 QEMU 场景 PASS |
| CLI 冒烟 | `yaoc 运行` 记录样例输出 `点〔横 三、纵 九〕`（18 步、状态 0）；错误样例输出 `不是偶数`（25 步、状态 0） |

范围边界：物是运行期共享值，取字段按字段名在运行期查找；物只在声明它的模块里能 `造`，`外传` 不导出物，跨模块只能传递、取字段与比较。错误是**值**而不是异常：没有抛出/捕获块与栈展开，除零等运行期错误仍直接中止程序；错误值不参与算术，条件把错误视为不成立。

## 2026-12-08 爻言 M1a：位运算与字节缓冲验收

```powershell
cargo test -p vantheor-yaoyan --target x86_64-pc-windows-gnu --offline
target\x86_64-pc-windows-gnu\debug\yaoc.exe 自举 lang\selfhost\compiler.爻文 lang\examples\words.爻文
python tools\vantheor.py test --timeout 60
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | `cargo test -p vantheor-yaoyan` 41 项通过（新增 5 项）：位运算数值与优先级、移位量取低六位与负数右移、`位非`、缓冲追加/存/取/转文、字节越界与非法 UTF-8 拒绝 |
| 位运算语义 | `六 位与 三`=2、`十二 位或 三`=15、`十二 位异或 十`=6、`一 左移 四`=16、`二 左移 六十四`=2（移位量取低六位）、`负 八 右移 一`=负四、`位非 零`=负一；`一 左移 二 加 一`=8（加法先算）、`二 位或 一 等于 一`=3（`等于` 先算） |
| 缓冲语义 | 依次追加 229/165/189 后 `缓冲转文` 得 `好`，`取字节项 零` 得 229，`存字节` 原位改写生效，`长度` 返回 3；值 300 与单字节 255 分别报“不在 0 到 255 之间”和“不构成 UTF-8 文本” |
| 自举固定点 | 与第三版基线一致：第一级 函数=61 常量=116 代码=13087 字节，第二级 15571 字节，`固定点成立 字节=15571 函数=61 常量=116`；`words.爻文` 7 行输出不变 |
| 全量回归 | `python tools\vantheor.py test --timeout 60` 通过，boot-release / boot-debug-exit / boot-missing-kernel / boot-invalid-elf 4 场景 PASS |

范围边界：位运算与缓冲只加在宿主编译器与 VM；`lang/selfhost/compiler.爻文` 的词表仍为第三版基础词，不认识 `位与` 等新词与 `新建缓冲` 等新内建，自举固定点因此保持原值；容器格式与版本 2 不变（只追加操作码，不改变布局）。记录（`物 … 有 …`）与错误值尚未实现。

## 2026-12-07 爻言第三版「话本式」与去影子验收

```powershell
python tools/vantheor.py test --timeout 60
target\x86_64-pc-windows-gnu\debug\yaoc.exe 自举 lang\selfhost\compiler.爻文 lang\examples\words.爻文
target\x86_64-pc-windows-gnu\debug\yaoc.exe 生成 lang\examples\words.爻文
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | `cargo test -p vantheor-yaoyan` 36 项通过：中文数字解析与回写、句号/冒号句式、算术优先级、文本拼接与中文数字输出、递归、分支、循环、模块导出且仅初始化一次、循环导入拒绝、`此刻`/`退出` ABI、`读文`/`取参` ABI、清单 `新建/添入/取出/改存/连串/长度`、字节级文本 `字节/截段/取字/认数`、越界与切断字符报错、三值逻辑 `未定`、英文名字拒绝、参数数量校验、未定义名字、除零、类型错误、步数上限、容器往返与反汇编、随仓库源码无拉丁字母 |
| 白话句式 | 源码像话本：`定 结果 为 以 十 问 阶乘 。`、`倘若 数 不大于 一 ： … 否则 ： … 至此 。`、`但凡 数 小于 十 尚 立 ， 便 反复 如此 ： … 至此 。`、`言 「阶乘 」 加 以 结果 问 转文 。`；无花括号、分号、圆括号与等号，`「」` 是文本、`（…）` 是注释、整数是中文数字，`未定` 是三值；关键字表全部换成白话词（`定 改 言 答 以 倘若 否则 至此 但凡 尚 立 便 反复 如此 需 办 毕 外传 取 之 书 问 且 或 非 负 加 减 乘 除以 取余 等于 不等于 小于 不大于 大于 不小于 是 否 未定`） |
| 中文扩展名 | 源码 `.爻文`、产物 `.爻码`；`yaoc 生成 lang/examples/words.爻文` 写出 `lang/examples/words.爻码`（728 字节、3 函数、13 常量、4 全局、400 字节代码），`yaoc 运行` 按魔数直接执行该容器（执行 298 步、状态 0） |
| 自举固定点 | `yaoc 自举` 输出：第一级 函数=61 常量=116 代码=13087 字节 → 第二级自编译 15571 字节 → `固定点成立 字节=15571 函数=61 常量=116`（两轮产物逐字节相同） |
| 自举语义一致 | 自举产物编译 `lang/examples/words.爻文` 的输出与宿主编译器逐行一致（7 行：`阶乘 一、二、六、二十四、一百二十`、`字节 十二`、`首字节 二百三十一`、`切片 言语`、`码点 A`、`数 一百二十四`、`判定 奇数 偶数`） |
| 自举自动化 | `python tools/vantheor.py test` 内置自举检查，输出 `PASS selfhost yaoc: 固定点成立 字节=15571 函数=61 常量=116` |
| 去影子 | 反汇编助记符全中文（`推整 推文 推空 推疑 载 存 载全 存全 弃 加 减 乘 除 余 等 不等 小于 不大于 大于 不小于 非 且 或 跳 若不 调 返 言 转文 此刻 退出 止 建列 增项 取项 存项 连 长度 字节 截段 取字 认数 是数 读文 取参`），偏移与操作数用十进制，容器魔数为 UTF-8 的 `爻言码`（9 字节、版本 2），`yaoc` 子命令为 `生成/运行/检查/反汇编/自举/版本`，错误与状态前缀为 `爻言：` |
| 文件程序 | 启动自检运行 `/apps/演示.爻文`，它 `取 「/apps/数学库.爻文」 之 书 为 数学 。` 并循环累加 `翻倍(0..3)`，输出 `总计 十二 基数 四十`（steps=107，status=0） |
| 容器往返 | 同一程序经 `format::encode` → `format::decode` → 执行，输出不变，`container bytes=399` |
| `读文`/`取参` ABI | `/apps/读入.爻文` 读 `/apps/演示.爻文` 并打印 `读入 三百七十七 字节`，`取参(0)` 为空时打印 `无参数`（`read bytes=377`） |
| 终端 REPL/编辑器 | 经真实输入队列进入 `yaoyan`，键盘只有字母键，因此用数字命令 `:3`、`:2`、`:4`、`:7` 驱动编辑器（中文命令 `：样例`/`：运行`/`：保存`/`：退出` 同样可用）；递归 `阶乘(5)` 输出 `阶乘 一百二十`，保存 250 字节 |
| QEMU 场景 | boot-release / boot-debug-exit / boot-missing-kernel / boot-invalid-elf 共 4 场景 PASS |
| 串口证据 | `VANTHEOR yaoyan: file lines=1 steps=107 status=0 container bytes=399 read bytes=377 repl runs=1 output="阶乘 一百二十" saved=250`，位于 `VANTHEOR wm: controls maximize=` 之后、`VANTHEOR apps: frame ready checksum=` 之前 |

范围边界：爻言仅支持整数、文本、清单、做法、分支、循环与编译期模块链接；无浮点、结构体、闭包、动态模块加载、GC 与标准库；文本按 UTF-8 字节处理，`字节`/`截段` 以字节为单位，`取字` 接受完整 Unicode 码点并拒绝代理区；分词靠“空格分隔的整词 + 固定句式”，词与词之间要留空格；终端单行上限 48 字节，每程序 2,000,000 步上限、调用深度 128。三值只存在于语言层：机器仍是二进制（x86-64 无三值硬件，UTF-8 一个汉字 3 字节、单字节操作码、64 位整数）。自举编译器只覆盖“自举子集”（不含 `外传`/`取`/成员访问），无类型检查与优化，其产物与宿主编译器不逐字节相同，一致性由固定点与示例输出比对保证。“看不出任何语言的影子”指不借用形式：无借用关键字、括号、分号、等号、英文助记符、ASCII 魔数、英文命令行；条件、循环、调用是计算本身，无法也不应消除。终端键盘路径为扫描码 ASCII，故 REPL 演示用数字命令载入中文样例而不是键入中文。

## 2026-12-07 增量重绘与帧耗时验收（Round 5）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空数据盘、文件型 COM1）连续启动两次并跑异常探针；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py build
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
python tools/vantheor.py release --version 0.8.0
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过（启动 ABI 3、ELF 4、Ed25519 7、FS 10、HW ABI 6、完整性 9、IPC 3、Linux ABI 5、内存 10、VFS 5、Win ABI 7），Python 5 项通过 |
| QEMU 场景 | boot-release / boot-debug-exit / boot-missing-kernel / boot-invalid-elf 共 4 场景通过 |
| 局部重绘覆盖 | `VANTHEOR gfx: repaint pixels=290048`：窗口移动只重绘 290,048 像素，占 2,304,000 整屏的 12.6% |
| 逐像素等价 | 局部重绘读回 `0x45472266edfbc1bc`，全屏重绘同一状态读回 `0x45472266edfbc1bc`，断言相等；`ok=1` |
| 帧耗时 | QEMU：整帧 32,428,496 周期，局部 4,069,070 周期（约 12.5%），与像素比例一致；VMware 内 TSC 不递增（两者均 10001），因此耗时只引用 QEMU |
| 交互回归 | 交通灯最大化/还原、最小化/关闭与 Dock 恢复（`geometry=1 hidden=1 redisplays=2`）、标题栏拖动、光标行编辑断言保持通过 |
| 桌面/应用帧 | `desktop: frame ready checksum=0x8e59f2ccfdb58533 colors=45 lit=2304000`；`apps: frame ready checksum=0x4cec4c7c895a262e colors=51 lit=2304000` |
| 自证账本 | VMware 两次启动均为 `records=64 head=e745ca02a453174bca5a9d4643cda38088c21f5eef9ca0e2f51b53d948fa9ad2`；QEMU 为 `records=64 head=2f5d8345eca651cfbc3a65dfb6ff81539b8c8895e99fe2f8766b9efcac1f14b7`，离线验证器均通过 |
| 异常探针 | `INT3`、低地址 `#PF`、IST2 保护页 `#PF` 回归通过 |
| 发布产物 | `release --version 0.8.0` 输出 BOOTX64.EFI/KERNEL.ELF/vantheor.img 三项摘要，`manifest verified artifacts=3` |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-opgs0yt_\release\vantheor.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

明确边界：仍无逐帧渲染循环与动画；damage 矩形由调用者计算，本自测只覆盖窗口移动，键盘、焦点切换与 Dock 悬停尚未自动推导 damage；无双缓冲与垂直同步。

## 2026-12-07 macOS 风窗口控制与最小化/关闭恢复验收（Round 4）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation，配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次，异常探针镜像启动一次；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py build
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
python tools/vantheor.py release --version 0.8.0
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过（启动 ABI 3、ELF 4、Ed25519 7、FS 10、HW ABI 6、完整性 9、IPC 3、Linux ABI 5、内存 10、VFS 5、Win ABI 7），Python 5 项通过 |
| QEMU 场景 | boot-release / boot-debug-exit / boot-missing-kernel / boot-invalid-elf 共 4 场景通过 |
| 交通灯渲染 | 仅桌面帧即 `checksum=0x8e59f2ccfdb58533 colors=45 lit=2304000`：三个新颜色圆点与高光进入静态帧，颜色数与点亮像素断言通过 |
| 最大化/还原 | `VANTHEOR wm: controls ... geometry=1`：终端交通灯绿点触发最大化后，窗口边界逐项等于工作区几何；再次点击后回到最大化前的浮动几何 |
| 最小化/关闭恢复 | 同一行为 `maximize=1 minimize=1 close=1 restore=2 hidden=1 redisplays=2`：文件浏览器最小化、设置关闭后均从合成帧消失，Dock 图标 1/3 点击后重新可见 |
| 交互回归 | 标题栏拖动、终端光标行编辑、历史召回、`Tab`/`Shift+Tab` 焦点循环断言保持通过；聚焦用的标题栏点击已移到标题栏中点，不会误触左侧圆点 |
| 桌面绘制 | `apps: frame ready checksum=0x4cec4c7c895a262e colors=51 lit=2304000`：恢复后的窗口与三圆点进入应用帧，颜色数与非零断言通过 |
| 自证账本 | VMware 两次启动均为 `records=64 head=e745ca02a453174bca5a9d4643cda38088c21f5eef9ca0e2f51b53d948fa9ad2`；QEMU 为 `records=64 head=2f5d8345eca651cfbc3a65dfb6ff81539b8c8895e99fe2f8766b9efcac1f14b7`，离线验证器按各自保留记录重算均通过 |
| 异常探针 | `INT3`、低地址 `#PF`、IST2 保护页 `#PF` 回归通过 |
| 发布产物 | `release --version 0.8.0` 输出 BOOTX64.EFI/KERNEL.ELF/vantheor.img 三项摘要，`manifest verified artifacts=3` |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-2_fvjf48\release\vantheor.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

明确边界：合成器仍是单帧静态软件渲染，圆点无悬停动画与缩放过渡；关闭只隐藏窗口并保留应用内存状态，尚未实现进程销毁或应用重启；最大化吸附固定工作区，不支持分屏、贴边与多显示器；最小化没有 Dock 缩略图预览。

## 2026-12-07 指针拖动窗口与终端光标行编辑验收（Round 3）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation，配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次，异常探针镜像启动一次；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py build
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过（启动 ABI 3、ELF 4、Ed25519 7、FS 10、HW ABI 6、完整性 9、IPC 3、Linux ABI 5、内存 10、VFS 5、Win ABI 7），Python 5 项通过 |
| QEMU 场景 | boot-release / boot-debug-exit / boot-missing-kernel / boot-invalid-elf 共 4 场景通过 |
| 标题栏拖动 | `VANTHEOR apps: window drag moves=3 delta=24,18 from=208,232 to=232,250`：脚本在终端标题栏按下、分 3 步拖动并释放，窗口位移与请求一致，且仍处于可用区内；拖动同时提升并聚焦该窗口 |
| 终端行编辑 | `VANTHEOR apps: shell edit cursor_moves=5 deletes=1 reply="abcz"`：`echo abc` 左移 3 次、行中插入 `x`、`Delete` 删除 `a` 后执行得到 `xbc`；随后 `abc`+`Home`+前置 `echo `+`End`+追加 `z` 执行为 `abcz`。会话命令数为 13（10 条脚本命令 + 1 次历史重放 + 2 次编辑命令） |
| 历史回归 | `VANTHEOR apps: shell history recalls=4 clears=1` 保持不变；`↑`/`↓` 召回后光标位于行尾 |
| 反向导航 | `VANTHEOR apps: keyboard focus cycles=5 windows=5` 与 `keyboard reverse cycles=5 windows=5` 均通过，`Tab`/`Shift+Tab` 未被行编辑按键破坏 |
| 桌面绘制 | `apps: frame ready checksum=0x172f2151cd2825ac colors=51 lit=2304000`：移动后的窗口与行中光标进入静态帧，颜色数、点亮像素断言通过 |
| 自证账本 | VMware 两次启动均为 `records=64 head=e745ca02a453174bca5a9d4643cda38088c21f5eef9ca0e2f51b53d948fa9ad2`；QEMU 本次为 `records=64 head=2f5d8345eca651cfbc3a65dfb6ff81539b8c8895e99fe2f8766b9efcac1f14b7`，离线验证器按各自保留记录重算均通过 |
| 异常探针 | `INT3`、低地址 `#PF`、IST2 保护页 `#PF` 回归通过 |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-dlyye1uv\release\vantheor.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

## 2026-12-07 交互可用性、Windows 版本查询与账本 schema 绑定验收（Round 2）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation，配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次，异常探针镜像启动一次；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py build
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
python tools/vantheor.py release --version 0.8.0
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过（启动 ABI 3、ELF 4、Ed25519 7、FS 10、HW ABI 6、完整性 9、IPC 3、Linux ABI 5、内存 10、VFS 5、Win ABI 7），Python 5 项通过 |
| QEMU 场景 | boot-release / boot-debug-exit / boot-missing-kernel / boot-invalid-elf 共 4 场景通过 |
| 终端历史 | `VANTHEOR apps: shell history recalls=4 clears=1`：`↑`+回车重放上一条命令后在历史中上/下移动 3 次，`Esc` 清空 1 次；会话命令数为 11（10 条脚本命令 + 1 次历史重放） |
| 输入可见性 | `draw_terminal` 绘制 `$ ` 提示符、实时输入行与块光标，脚本键入内容不再不可见；桌面帧校验和非零、颜色数与点亮像素断言仍通过 |
| 反向导航 | `VANTHEOR apps: keyboard reverse cycles=5 windows=5`：`Shift+Tab` 反向遍历全部 5 个窗口；正向 `keyboard focus cycles=5 windows=5` 同步通过 |
| Windows 版本查询 | `VANTHEOR windows: PE loaded ... imports=4`；`version compat=0.8 build=800`；`compat verified imports=4 calls=7 exit=0`。`GetVersion` 返回 `0x03200800`，guest 断言 major=0/minor=8/build=800 |
| 账本 schema 绑定 | `VANTHEOR release: ledger schema=vantheor-audit/1 sha256=1467acaa4b86a20aa1e13b3ad322edb0bc0414203f918b5073fa59b7b7301c7f`；QEMU 与离线验证器都重算该摘要并要求与签名清单一致 |
| 自证账本 | `VANTHEOR attest: records=64 head=e745ca02a453174bca5a9d4643cda38088c21f5eef9ca0e2f51b53d948fa9ad2`，两次启动一致 |
| 异常探针 | `INT3`、低地址 `#PF`、IST2 保护页 `#PF` 回归通过 |
| 发布产物 | `release --version 0.8.0` 输出 BOOTX64.EFI/KERNEL.ELF/vantheor.img 三项摘要，`manifest verified artifacts=3` |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-ar66p2gt\release\vantheor.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

## 2026-12-07 桌面视觉打磨与兼容身份统一验收（Phase 9 切片 E–F）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation，配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次，异常探针镜像启动一次；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py build
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过（启动 ABI 3、ELF 4、Ed25519 7、FS 10、HW ABI 6、完整性 9、IPC 3、Linux ABI 5、内存 10、VFS 5、Win ABI 7），Python 5 项通过 |
| QEMU 场景 | boot-release / boot-debug-exit / boot-missing-kernel / boot-invalid-elf 共 4 场景通过 |
| 桌面绘制 | 合成器回归通过：桌面帧校验和非零、颜色数 ≥ 8、点亮像素 ≥ 40；新增水印/渐变/光晕不改变帧校验断言语义 |
| Shell 身份 | `VANTHEOR shell$ uname` → `VANTHEOR shell: VANTHEOR 0.8 x86_64`（此前残留 `VANTHEOR 0.8 x86_64`） |
| Linux 身份 | `linux_smoke` 断言 `utsname` 六字段为 `Vantheor`/`vantheor`/`0.8.0`/`#1 VANTHEOR compatibility`/`x86_64`/`vantheor.local`，运行输出 `compat verified syscalls=9 exit=0` |
| Windows 兼容 | `compat verified imports=3 calls=5 exit=0`；该层不导出任何版本查询导入，未伪造版本 API |
| 自证账本 | `VANTHEOR attest: records=64 head=e745ca02a453174bca5a9d4643cda38088c21f5eef9ca0e2f51b53d948fa9ad2`，两次启动一致；视觉与字符串改动未触碰审计事件 |
| 异常探针 | `INT3`、低地址 `#PF`、IST2 保护页 `#PF` 回归通过 |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-rqpl0h0f\release\vantheor.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

## 2026-12-07 品牌改名 Vantheor 与自证启动账本验收

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation，配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次，异常探针镜像启动一次；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过，Python 5 项通过 |
| QEMU 场景 | boot-release / boot-debug-exit / exceptions / rejected 共 4 场景通过 |
| 自证启动账本 | `VANTHEOR attest: records=64 head=e745ca02a453174bca5a9d4643cda38088c21f5eef9ca0e2f51b53d948fa9ad2`，随后 `VANTHEOR audit: events=64 failures=0 slots=64` |
| 离线重算 | 工具按 `sha256(prev || "seq|kind|subject|object|status|tick\n")` 从 32 字节零链重算 64 条事件，链头与内核打印逐字节一致 |
| 跨重启一致性 | 同一镜像两次启动 head 完全相同（`e745ca…9ad2`）；异常探针镜像一致 |
| 断言 | `tools/vantheor.py` 强制 `records == 打印事件数` 且 `重算链 == head`，不匹配即失败 |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-2k0ei2nn\release\vantheor.serial.log`、`...\release\boot1.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

## 2026-12-07 Shell 实时命令与键盘窗口导航验收（Phase 9 切片 D）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation，配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次，异常探针镜像启动一次；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过，Python 5 项通过 |
| Shell 实时命令 | `VANTHEOR shell: done commands=10`；`free heap used=0 free=4096 arenas=1 frames_free=52346`，`uptime ticks=306 switches=306`，`ps threads=4 thread0_ticks=153 thread1_ticks=153`，`audit events=64 failures=0 overwrites=15`（VMware 为 16） |
| 终端命令集合 | 原生终端脚本回放 10 条命令，`VANTHEOR apps: session windows=5 commands=10 files=open installed=90 accent=0x7ee787` |
| 键盘窗口导航 | `VANTHEOR apps: keyboard focus cycles=5 windows=5`：连续按 `Tab` 依次聚焦全部 5 个窗口，无指针也能切换 |
| 断言强化 | `tools/vantheor.py` 要求 `shell/apps commands=10`、`keyboard cycles == windows == 5`，且 `BOOT_TAIL` 校验键盘焦点行顺序 |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-__2t0e0i\release\vantheor.serial.log`、`...\release\boot1.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

## 2026-12-07 错误路径收敛、AHCI 恢复与长时间运行验收（Phase 9 切片 C）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次，异常探针镜像启动一次；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过，Python 5 项通过；`vantheor-memory` 堆新增 `free_bytes` 统计仍由既有 10 项用例覆盖 |
| 长时间运行 | `VANTHEOR stability: soak ticks=300 switches=300 samples=74 overwrites=15 heap_used=0 heap_delta=0 arenas=1 frame_cycles=18 frame_delta=0 ahci_attempts=0 ahci_retries=0 ahci_failures=0`（QEMU 无 AHCI 数据盘）；VMware 为 `ahci_attempts=37`（数据盘读写真实计数），三项恢复计数均为 0 |
| 堆与页帧不泄漏 | 采样前后 `heap_delta=0`、`frame_delta=0`、`arenas` 不变；任一漂移即走统一致命路径并停驻 |
| 审计环形缓冲 | 300 tick 内写入 74 条 stability 事件，`overwrites=15`，缓冲保持 `events=64 failures=0 slots=64`，未增长、未崩溃 |
| AHCI 恢复 | 数据路径先失败再读 `PxSSTS.DET`：设备仍在则复位端口并重试一次，设备消失则返回 `AHCI device detached` 并降级；本次实测 `ahci_retries=0 ahci_failures=0` |
| 错误路径收敛 | panic 与致命异常统一为“打印 → 记录 `fault` 审计事件 → 输出审计摘要 → 停驻”；VMware 异常探针镜像仍通过 |
| 持久化回归 | 首次 `boots=1 slot=A pending=B result=staged`，第二次 `boots=2 slot=B pending=B result=pending`，随后 `slot confirmed active=B` |
| 降级路径 | QEMU 无数据盘时 `VANTHEOR persist: unavailable reason=no-disk` 记为 skipped，`failures=0`，引导继续进入桌面 |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-anqhymox\release\vantheor.serial.log`、`...\release\boot1.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

## 2026-12-07 签名信任根、W^X 审计与审计日志验收（Phase 9 切片 B）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次，异常探针镜像启动一次；QEMU 侧运行四个启动场景。

```powershell
python tools/vantheor.py test --timeout 120
python tools/vantheor.py vmware-test --timeout 120
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 69 项 Rust 通过（新增 `vantheor-ed25519` 7 项：SHA-512 NIST 空串/abc、流式一致性、RFC 8032 TEST 1/2/3 逐字节比对、篡改消息/签名/非规范 S 拒绝），Python 5 项通过 |
| 启动验签 | `VANTHEOR release: certificate root serial=1 name=vantheor-root pq=lms-sha256-m32-h5 verify=ok root=0a9aac3160a6a7f5`、`certificate leaf serial=2 name=vantheor-release issuer=0a9aac3160a6a7f5 ed25519=a5812e7f1b837811 pq=a3916ef6c1ed8a12 verify=ok`、`VANTHEOR release: signature hybrid ed25519+lms-sha256-m32-h5 verify=ok signer=a5812e7f1b837811 root=0a9aac3160a6a7f5 manifest=1077 bytes volume_digests=9`，随后三项 `VANTHEOR release: verify ... sha256=...` 均通过 |
| W^X 审计 | `VANTHEOR security: wx audit pages=59176 executable=44 writable=59117 violations=0`；`violations != 0` 或零页即停机 |
| 审计日志 | 两次启动均输出 `VANTHEOR audit: last kind=persist subject=confirm object=boot-slot status=ok` 与 `VANTHEOR audit: events=7 failures=0 slots=64` |
| 持久化回归 | 首次 `boots=1 slot=A pending=B result=staged`，第二次 `boots=2 slot=B pending=B result=pending`，状态跨重启保留 |
| 降级路径 | QEMU 无数据盘时 `VANTHEOR persist: unavailable reason=no-disk` 记 skipped，`failures=0`，引导继续进入桌面 |
| 异常回归 | 探针镜像通过 |

证据路径：`VMware 安装目录下的 VANTHEOR-OS-tests/run-385swfk2\release\boot1.serial.log`、`...\release\vantheor.serial.log`、`...\exceptions\vantheor.serial.log`；QEMU 见 `build\boot-release.serial.log`。

## 2026-12-07 VMware 持久化存储与 A/B 槽位验收（Phase 9 切片 A）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、系统 SATA 盘、8 MiB 空 SATA 数据盘和文件型 COM1。常规镜像连续启动两次（第二次复用同一虚拟机目录与数据盘），异常探针镜像启动一次。

```powershell
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 62 项 Rust 通过（新增 VANTHEOR FS 10 项：boot.state 编解码与损坏拒绝、A/B 状态机确认/回滚、CRC32、镜像头与校验和、文件表拒绝路径、覆盖写复用表项、格式化/挂载/容量、跨挂载 CRC、双元数据块择优与撕裂回退、表满容量），Python 5 项通过 |
| AHCI 读写 | 两块盘均被识别为 `flush=basic`；对 8 MiB 数据盘完成格式化、文件写入与 `FLUSH CACHE`，全部成功 |
| 首次启动 | `VANTHEOR persist: formatted seq=2 sectors=16384`，随后 `state boots=1 slot=A pending=B result=staged saved=yes` 与 `slot confirmed active=A boots=1 saved=yes` |
| 第二次启动 | 未再出现 `formatted`；`state boots=2 slot=B pending=B result=pending saved=yes` 与 `slot confirmed active=B boots=2 saved=yes`，证明状态跨重启保留且待切换槽位被正确引导 |
| 降级路径 | QEMU 中 AHCI 控制器存在但无磁盘，输出 `VANTHEOR persist: unavailable reason=no-disk`，随后正常进入 VFS 与桌面，持久化失败不阻断引导 |
| 异常回归 | 探针镜像通过，持久化逻辑不影响异常处理路径 |

实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-3vxia8xd\`；首次启动串口为 `release\boot1.serial.log`，第二次为 `release\vantheor.serial.log`。

```text
VANTHEOR hw: ahci disk port=0 sectors=131072 model="VMware Virtual SATA Hard Drive" flush=basic
VANTHEOR hw: ahci disk port=1 sectors=16384 model="VMware Virtual SATA Hard Drive" flush=basic
VANTHEOR persist: formatted seq=2 sectors=16384
VANTHEOR persist: state boots=1 slot=A pending=B result=staged saved=yes
VANTHEOR persist: slot confirmed active=A boots=1 saved=yes
```

第二次启动：

```text
VANTHEOR persist: state boots=2 slot=B pending=B result=pending saved=yes
VANTHEOR persist: slot confirmed active=B boots=2 saved=yes
```

调试记录：VMware 虚拟 SATA 盘在 `IDENTIFY` 中声明支持 `FLUSH CACHE`，但初次直接发送 `0xEA`/`0xE7` 均返回 `ABRT`（`PxTFD=0x441`）。根因是设备写缓存初始未启用；现在探测时先发送 `SET FEATURES(0x02)` 使能写缓存，并对能力位做一次实测校验（谎报时降级为 `flush=none` 并输出 `flush downgraded`）。

当前范围与限制：仅格式化首两扇区全零的独立数据盘，GPT/MBR/其它签名盘一律跳过；VANTHEOR FS 为单盘、32 个文件、单文件 ≤4 KiB、无目录、无权限、无签名；`boot.state` 是当前唯一持久化文件；未实现持久化安装镜像、断电注入测试、NCQ/热插拔与多盘选择策略；未在物理机验证。

## 2026-12-07 VMware 完整性校验与可审计发行验收（Phase 8）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和文件型 COM1。常规与异常探针镜像分别启动，两台虚拟机均在验证后关机。

```powershell
python tools/vantheor.py build
python tools/vantheor.py release --version 0.8.0
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 52 项 Rust 通过（新增完整性原语 9 项：NIST SHA-256 三种向量与一百万字节、分块一致性、hex 往返与拒绝、版本数值比较、升级确认、尝试耗尽回滚、手动回滚、降级拒绝），Python 5 项通过 |
| 构建期摘要 | `kernel/build.rs` 读取真实 ELF64、PE32+ 与 `hello.nap` 并在构建后计算 SHA-256，经 `cargo:rustc-env` 注入；构建成功，无摘要缺失 |
| 发行清单 | `release --version 0.8.0` 生成 `build/release/0.8.0/`，写入后重新读取三个产物并输出 `manifest verified artifacts=3`，大小与摘要一致 |
| 启动期校验 | VFS 就绪后、兼容程序执行前校验三类内嵌载荷；三项摘要均匹配并输出 `VANTHEOR release: verify ...`，随后才进入 Linux/Windows 兼容会话 |
| 安装期校验 | Installer 写入前校验包摘要，写入后回读并比较字节与 SHA-256；输出安装摘要，与启动期包摘要完全一致 |
| 摘要一致性断言 | `vantheor.py` 断言三类载荷摘要非零且互不相同，安装摘要等于启动期包摘要，大小一致 |
| 异常回归 | 探针版仍以真实 `INT3`、低地址 `#PF` 与 IST2 保护页 `#PF` 通过，之后同样完成完整性校验、兼容会话与桌面合成 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-xwbi88ya\`。常规与探针串口分别保存在 `release\vantheor.serial.log` 和 `exceptions\vantheor.serial.log`。

```text
VANTHEOR kernel: vfs ready nodes=4
VANTHEOR release: verify linux sha256=4a07b08a442128ca1fa52c2be81cd2e9d5d33ec2210069f427502e9ca1111b40 bytes=10816
VANTHEOR release: verify windows sha256=22bbbc48bec221adb0c9259f9fe905699690ddd516b2d80b3f1cd6893623d634 bytes=3072
VANTHEOR release: verify package sha256=b109b78ee01f88ea88fd4be422e240fa5ab9c47ff3c9b6da00b5ebcbb93736ab bytes=90
VANTHEOR release: install package sha256=b109b78ee01f88ea88fd4be422e240fa5ab9c47ff3c9b6da00b5ebcbb93736ab verified bytes=90
```

发行工具自校验实录：

```text
VANTHEOR release: artifact BOOTX64.EFI sha256=<64 hex>
VANTHEOR release: artifact KERNEL.ELF sha256=<64 hex>
VANTHEOR release: artifact vantheor.img sha256=<64 hex>
VANTHEOR release: manifest verified artifacts=3
VANTHEOR release: manifest build/release/0.8.0/manifest.json version=0.8.0 artifacts=3
```

当前范围与限制：完整性校验只证明内容与构建期摘要一致，不证明来源。没有私钥签名、证书链、信任根或 Secure Boot，清单本身可被替换。本里程碑内 A/B 槽位与回滚状态机只有宿主单测，未接入持久化存储；该缺口已在后续 [Phase 9 切片 A](#2026-12-07-vmware-持久化存储与-ab-槽位验收phase-9-切片-a) 补齐。没有恢复分区、自动恢复环境、网络更新或发行密钥轮换。上述范围不得描述为已具备安全启动或可回滚的持久化更新。

## 2026-12-07 VMware 硬件发现与 ATA 磁盘验收（Phase 7）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和文件型 COM1。常规与异常探针镜像分别启动，两台虚拟机均在验证后关机。

```powershell
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 43 项 Rust 通过（启动 ABI 3、加载器 4、硬件 ABI 6、IPC 3、ELF64 与 Linux ABI 5、PE32+ 解析 7、页帧与堆 10、VFS 5），Python 5 项通过 |
| ACPI 传递 | 启动 ABI 升至 v3，加载器从 UEFI 配置表取 RSDP 物理地址并写入引导信息；内核打印 `boot ABI v3 map descriptors=` 后继续 |
| RSDP 校验 | 校验扩展校验和；`revision>=2` 时读取 length、XSDT 地址与扩展字段，签名不符、校验和错误、短表均拒绝（6 项宿主单测） |
| PCI 枚举 | 机制 #1 扫描总线 0–255；实测 7 个设备，其中存储类 2、显示类 1、USB/网络/音频 0 |
| AHCI 控制器 | 定位 class `0x01`/subclass `0x06`，BAR5 `0xff818000`，版本 `0x10300`，实现端口 30 个 |
| ATA IDENTIFY | 端口 0 签名 `0x101`、SSTS DET=3；VANTHEOR 自建命令列表/FIS/命令表完成 `IDENTIFY DEVICE`，读出 131072 个 512 字节扇区与型号 `VMware Virtual SATA Hard Drive` |
| ACPI 表发现 | RSDP `0xfbf3000`、revision 2、OEM `VMWARE`、根表 6 个条目；找到 `FACP`，`SCI_INT=9`、`PM1a_CNT_BLK=0x444` |
| 异常回归 | 探针版仍以真实 `INT3`、低地址 `#PF` 与 IST2 保护页 `#PF` 通过，之后同样完成全部桌面合成 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-c8_y7181\`。常规与探针串口分别保存在 `release\vantheor.serial.log` 和 `exceptions\vantheor.serial.log`。

```text
VANTHEOR hw: pci devices=7 storage=2 usb=0 network=0 audio=0 display=1
VANTHEOR hw: ahci abar=0xff818000 version=0x10300 ports=30
VANTHEOR hw: ahci disk port=0 sectors=131072 model="VMware Virtual SATA Hard Drive"
VANTHEOR hw: acpi rsdp=0xfbf3000 revision=2 oem=VMWARE entries=6 fadt=yes sci=9 pm1a=0x444
```

调试记录：早期实现把 PRDT 的 Data Byte Count 写在表项偏移 `0x88`（保留 DWORD），实际应为 `0x8C`。这导致零长度 DMA，设备以 `ABRT` 结束命令（`PxIS.TFES=1`、`PxTFD=0x441`、`PRDBC=0`）。修正后 IDENTIFY 通过。

当前范围与限制（Phase 7 当时）：仅在 VMware 虚拟硬件上验证。PCI 仅枚举并分类，未启用总线主控、MSI/MSI-X 或设备电源状态；AHCI 当时仅支持端口复位后的单条 `IDENTIFY DEVICE`，块读写、写缓存 FLUSH 与中断已在后续 [Phase 9 切片 A](#2026-12-07-vmware-持久化存储与-ab-槽位验收phase-9-切片-a) 补齐（中断、热插拔与 NCQ 仍未实现）；NVMe、XHCI/USB、网络、音频驱动未实现，测试虚拟机中也不存在这些设备；ACPI 仅做表发现，未接管 SCI、AML 解释器、电源按钮或睡眠状态；未在物理机上启动。上述范围不得描述为完整硬件支持。

## 2026-12-07 VMware Windows 兼容子系统验收（Phase 6）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和文件型 COM1。常规与异常探针镜像分别启动，两台虚拟机均在验证后关机。

```powershell
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 37 项 Rust 通过（启动 ABI 3、加载器 4、IPC 3、ELF64 与 Linux ABI 5、PE32+ 解析 7、页帧与堆 10、VFS 5），Python 5 项通过 |
| PE32+ 加载 | 构建期内嵌 PE 被解析为 base `0x8000000000`、入口 `0x8000001030`、4 个节、5 个用户页、3 个导入；错误 magic、异地 machine、越界入口、缺失导入目录与坏导入名由宿主单测拒绝 |
| 节权限映射 | `.text` 可执行只读、`.rdata` 只读、`.data`/`.nvaidat` 可写、BSS 清零；兼容 stub 位于镜像之后的独立可执行页 |
| 导入补丁 | 构建脚本回填描述符 ILT/Name/IAT RVA 与 `DataDirectory[1]`；内核按名称解析 `KERNEL32.dll` 的三个导入并把 IAT 槽改写为 ring 3 stub 地址 |
| `int 0x41` 网关 | 新增 DPL 3 门与专用分发分支；软件中断不再进入设备 IRQ 的 EOI 路径，参数从 RCX/RDX/R8/R9 读取 |
| Win32 服务 | `WriteFile` 输出两段 UTF-8 并回写写入字节数，`GetTickCount` 单调不回退，`ExitProcess(0)` 经内核恢复帧返回启动路径；共 5 次兼容调用 |
| 异常回归 | 探针版仍以真实 `INT3`、低地址 `#PF` 与 IST2 保护页 `#PF` 通过，之后同样完成 Windows 兼容会话与桌面合成 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-luyz0l3z\`。常规与探针串口分别保存在 `release\vantheor.serial.log` 和 `exceptions\vantheor.serial.log`。

```text
VANTHEOR windows: PE loaded base=0x8000000000 entry=0x8000001030 sections=4 pages=5 imports=3
VANTHEOR windows: hello from PE32+
VANTHEOR windows: import dispatch ok
VANTHEOR windows: compat verified imports=3 calls=5 exit=0
VANTHEOR kernel: framebuffer ready 1920x1200 stride=1920 format=1
```

当前范围与限制（本节记录 v1 时代的状态）：兼容层只加载构建期嵌入的单个 PE32+，当时仅支持 `KERNEL32.dll` 的 `WriteFile`/`GetTickCount`/`ExitProcess` 三个导入。DLL 动态加载与重定位、真实 Win32 窗口过程与消息循环、GDI/Direct3D、注册表、NT 原生系统调用、Windows 线程与同步对象、音频与输入接口当时均未实现。**后续已补**：shim 扩到 23 个入口、内存注册表、窗口类与真实消息循环（`DispatchMessageA` 在 ring 3 调用窗口过程）；仍未实现的是 DLL 重定位、SEH、NT 对象/同步、Direct3D、音频、输入投递与桌面合成器集成。上述范围不得描述为可运行常见 Windows 桌面软件。

## 2026-12-07 VMware Linux 兼容子系统验收（Phase 5）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和文件型 COM1。常规与异常探针镜像分别启动，两台虚拟机均在验证后关机。

```powershell
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 30 项 Rust 通过（启动 ABI 3、加载器 4、IPC 3、ELF64 与 Linux ABI 5、页帧与堆 10、VFS 5），Python 5 项通过 |
| ELF64 加载 | 构建期内嵌的静态 x86_64 程序被解析为 2 个 `PT_LOAD`，入口 `0x8000000030`，占用 2 个用户页；错误 magic、异地 machine、越界 entry、截断文件与多段重叠均由宿主单测拒绝 |
| 独立页表 | 用户镜像复用 L4 slot 1 的 2 MiB 窗口：代码页只读可执行、数据页只读、两页栈可写且 NX；内核切换到用户 CR3 后仍能访问串口与页帧 |
| SYSCALL/SYSRET | 配置 `EFER.SCE`、`STAR`、`LSTAR`、`SFMASK` 后进入 ring 3；返回 CS=`0x23`、SS=`0x1b`，内核栈 16 KiB，10 项寄存器帧与 ABI 一致 |
| 系统调用 | 共 9 次调用：`write`（两次，共 71 字节 UTF-8）、`getpid=1`、`uname`（6×65 字段）、`clock_gettime`、`mmap`、`futex` 两次、`exit=0` |
| mmap | 在活动用户 CR3 上补匿名页，返回请求地址 `0x8000040000`，用户写入并回读 `0x5a` 成功 |
| futex | `FUTEX_WAKE` 返回 0；无匹配等待者的 `FUTEX_WAIT` 返回 `-EAGAIN`（用户侧断言 `-11`） |
| 异常回归 | 探针版仍以真实 `INT3`、低地址 `#PF` 与 IST2 保护页 `#PF` 通过，之后同样完成 Linux 兼容会话与桌面合成 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-1tzikmt7\`。常规与探针串口分别保存在 `release\vantheor.serial.log` 和 `exceptions\vantheor.serial.log`。

```text
VANTHEOR kernel: user exit status=0
VANTHEOR linux: ELF loaded entry=0x8000000030 segments=2 pages=2
VANTHEOR linux: userland write via syscall
VANTHEOR linux: smoke program done
VANTHEOR linux: compat verified syscalls=9 exit=0 mmap=0x8000040000
VANTHEOR kernel: halt
```

当前范围与限制：兼容层只加载构建期嵌入的单个静态 ELF，`mmap` 仅支持兼容窗口内的匿名页。动态链接器、`libc` 符号解析、共享库、用户线程与 clone、真实信号投递、阻塞 futex 队列、`epoll`/`poll`、Unix 域套接字、`/proc` 与 `/dev` 虚拟文件、用户身份映射以及真实发行版二进制矩阵均未实现。`read` 目前固定返回 `EBADF`，尚未连接终端或文件；`futex` 无等待队列。上述范围不得描述为可运行常见 Linux 桌面应用。

## 2026-12-07 VMware 原生应用验收（Phase 4）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和文件型 COM1。常规与异常探针镜像分别启动，两台虚拟机均在验证后关机。

```powershell
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 29 项通过。Rust 24 项（启动 ABI 2、ELF 4、页帧与堆 10、VFS 5、IPC 3），Python 5 项 |
| Terminal | 经扫描码映射键入 `help`、`ls`、`cat /etc/motd`、`uname` 四条命令并回车；结果来自 ramfs，`commands=4` |
| Files | 列出 ramfs 根目录，点击选中 `readme.txt` 后回车打开，预览内容读取自 VFS，`files=open` |
| Monitor | 读取真实计数器：线程上限、LAPIC ticks、调度切换次数、窗口数与空闲页帧 |
| Settings | 回车在四种强调色间循环，颜色值同时写入合成器；重绘后校验和随之改变 |
| Installer | 创建 `/apps`，写入 `/apps/hello.nap` 并回读校验，`installed=23` 字节 |
| Dock 与焦点 | 五个 Dock 图标统一布局，点击打开或聚焦应用；会话结束时窗口数由 2 增至 5 |
| 合成器回归 | 应用会话后全屏回读校验和 `0x41b4b1177930579a`，43 种颜色；切换强调色后为 `0x2ab78ed61153dc02`，证明像素真实重绘 |
| 异常回归 | 探针版仍以真实 `INT3`、低地址 `#PF` 与 IST2 保护页 `#PF` 通过，之后同样完成应用会话与桌面合成 |
| 静态检查 | 构建无错误。构建仅保留 5 条既有 dead-code 提示 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-zdl4nxgj\`。常规与探针串口分别保存在 `release\vantheor.serial.log` 和 `exceptions\vantheor.serial.log`。

```text
VANTHEOR desktop: frame ready checksum=0x1fab12918e903f42 colors=41 lit=2304000
VANTHEOR apps: session windows=5 commands=4 files=open installed=23 accent=0x7ee787
VANTHEOR apps: frame ready checksum=0x41b4b1177930579a colors=43 lit=2304000
VANTHEOR apps: accent updated accent=0xbc8cff checksum=0x2ab78ed61153dc02
VANTHEOR kernel: halt
```

当前范围与限制：五个应用均为内核内原生状态机，尚无用户态应用 SDK、进程级应用沙箱、持久化配置和应用签名；Terminal 无管道、作业控制与用户态 shell；Files 仅浏览 ramfs 根目录；Installer 只验证本地包写入与回读，不访问网络；Monitor 无实时刷新线程；输入仍为脚本化事件回放，尚无真实键鼠中断注入。60 FPS 与高刷新率目标未测量。

## 2026-12-07 VMware 图形系统与桌面合成验收（Phase 3）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和文件型 COM1。常规与异常探针镜像分别启动，两台虚拟机均在验证后关机。

```powershell
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 29 项通过。Rust 24 项（启动 ABI 2、ELF 4、页帧与堆 10、VFS 5、IPC 3），Python 5 项 |
| 启动 ABI v2 | 加载器查询 GOP 并调用 `SetMode`，选定 `1920x1200 stride=1920 format=1`（BGRX）。`Framebuffer` 结构随引导信息传给内核 |
| 帧缓冲映射 | 内核在自有页表中以 MMIO 权限（写、无缓存、不可执行）身份映射扫描缓冲区，未与常规内存映射冲突 |
| 软件合成器 | 直接写 MMIO：绘制渐变壁纸、顶部菜单栏、Dock 和两个窗口。回读全屏 2304000 像素，校验和 `0xf20d94db0564b5c4`，采样到 42 种颜色 |
| 窗口管理 | 建立 Terminal 与 Files 两窗口，初始焦点 Terminal；移动后坐标 `x=208 y=232`。输入事件点击 Files 置顶后，z 序为 `0,1`，焦点 Files |
| 输入路径 | i8042 状态 `0x14`，控制器在线。事件队列处理 4 个脚本化事件（指针、按下、抬起、按键），指针位置 `1183,413` |
| 异常回归 | 探针版仍以真实 `INT3`、低地址 `#PF` 与 IST2 保护页 `#PF` 通过，之后同样完成桌面合成与回读 |
| 静态检查 | 构建无错误。修复了 ring 3 入口未保存/恢复 SysV callee-saved 寄存器导致的 `r15` 失效问题 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-s2m_ytf2\`。常规与探针串口分别保存在 `release\vantheor.serial.log` 和 `exceptions\vantheor.serial.log`。

```text
VANTHEOR loader: GOP 1920x1200 stride=1920 format=1
VANTHEOR kernel: user exit status=0
VANTHEOR kernel: framebuffer ready 1920x1200 stride=1920 format=1
VANTHEOR wm: windows=2 focus=terminal
VANTHEOR wm: terminal moved x=208 y=232
VANTHEOR input: i8042 status=0x14 online=true
VANTHEOR input: events=4 focus=files pointer=1183,413
VANTHEOR wm: zorder=0,1 focus=files
VANTHEOR desktop: frame ready checksum=0xf20d94db0564b5c4 colors=42 lit=2304000
VANTHEOR kernel: halt
```

当前范围与限制：图像为内核内软件渲染，直接写 UEFI GOP 线性帧缓冲，尚无 GPU 加速、多显示器、热插拔、DPI 缩放与动画系统；窗口管理为固定 4 槽、无缩放和无边框改尺寸；输入仅完成 i8042 探测与同一队列的脚本化事件回放，COM1 为只输出文件后端，尚无真实键鼠中断注入；60 FPS 与高刷新率目标未测量。

## 2026-12-07 VMware 核心系统服务验收（Phase 2）

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和文件型 COM1。常规与异常探针镜像分别启动，两台虚拟机均在验证后关机。

```powershell
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 29 项通过。Rust 24 项（启动 ABI 2、ELF 4、页帧与堆 10、VFS 5、IPC 3），Python 5 项 |
| VFS | ramfs 建立根、`/etc`、`/etc/motd` 和 `/readme.txt` 共 4 个节点。Shell 的 `ls /` 列出 `etc/` 与 `readme.txt`，`cat /etc/motd` 读到 `VANTHEOR OS Phase 2 ramfs` |
| IPC | 通道 0 建立。线程 B 在首个时间片发送 `hello from thread B`，启动线程在定时器继续运行时轮询收到并回显 |
| Ring 3 | CR3 切换到含用户窗口的新页表根，`iretq` 进入 CPL 3。`int 0x40` 记录 `cs=0x23`，`write` 输出用户消息后 `exit` 返回内核，`user exit status=0` |
| Shell | 脚本化回放 4 条命令，`done commands=4` |
| 异常回归 | 探针版仍以真实 `INT3`、低地址 `#PF` 与 IST2 保护页 `#PF` 通过，之后同样完成 Phase 2 验收 |
| 静态检查 | 构建无错误。曾修复用户程序长度立即数被汇编为绝对地址内存读取的问题 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-5dquji7n\`。常规与探针串口分别保存在 `release\vantheor.serial.log` 和 `exceptions\vantheor.serial.log`。

```text
VANTHEOR kernel: vfs ready nodes=4
VANTHEOR kernel: ipc ready channel=0
VANTHEOR kernel: preemption verified switches=6 a=4 b=3
VANTHEOR ipc: received "hello from thread B"
VANTHEOR shell: ready
VANTHEOR shell$ ls /
VANTHEOR shell: etc/ readme.txt
VANTHEOR shell$ cat /etc/motd
VANTHEOR shell: VANTHEOR OS Phase 2 ramfs
VANTHEOR shell: VANTHEOR 0.2 x86_64
VANTHEOR shell: done commands=4
VANTHEOR kernel: ring 3 syscall verified cs=0x23
VANTHEOR user: hello from ring 3
VANTHEOR kernel: user exit status=0
VANTHEOR kernel: halt
```

当前范围与限制：ramfs 是内存型后端，重启不保留数据；独立的 VANTHEOR FS 数据盘持久化已在 Phase 9 切片 A 落地，但尚未作为系统根文件系统挂载；IPC 为内核内非阻塞环形队列，尚无阻塞收发与能力传递；ring 3 仅演示单进程，尚无用户级多进程/线程调度与地址空间销毁；Shell 为脚本化回放，COM1 为只输出文件后端，尚无交互输入。用户页表切换在中断关闭且 APIC 停止后执行，因此本轮未覆盖 ring 3 与定时器抢占并存的场景。

## 2026-12-07 VMware 内核堆、APIC 定时器与单核抢占验收

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和文件型 COM1。常规与异常探针镜像分别启动，两个虚拟机均在验证后关机。

```powershell
python tools/vantheor.py vmware-test --timeout 90
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 21 项通过。Rust 16 项（含 4 项新堆测试：跨 arena 合并、碎片合并、释放重用、大对齐拒绝），Python 5 项 |
| 内核堆 | 预分配 1 个 4 KiB arena，`bytes=4096`。实际执行 64 字节写入、释放与原地重用自检 |
| 页帧 API | 物理页帧池在堆初始化后实测 `free=56710`。临时申请使空闲数减 1，释放后精确恢复，`cycle=verified` |
| APIC | 从 `IA32_APIC_BASE` 读出 `0xFEE00000`，通过自有页表新增非缓存恒等映射。PIT 通道 2 校准出 LAPIC 周期，`timer hz=100` |
| 单核抢占 | 两条内核线程在 100 Hz 定时器下轮转。串口记录 A 4 行、B 4 行，`switches=6`，证明中断返回路径切换了 RSP |
| 异常回归 | 探针版仍以真实 `INT3`、低地址 `#PF` 和 IST2 保护页 `#PF` 通过，之后同样完成堆、定时器与抢占验收 |
| 静态检查 | 构建无错误；堆自环缺陷已修复并由 `coalesces_neighbours_so_large_requests_succeed` 覆盖 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-3plrxjt5\`。常规与探针串口分别保存在 `release\vantheor.serial.log` 和 `exceptions\vantheor.serial.log`。

```text
VANTHEOR kernel: heap ready arenas=1 bytes=4096
VANTHEOR kernel: heap self-test passed
VANTHEOR kernel: frames free=56710 cycle=verified
VANTHEOR kernel: APIC base=0x00000000fee00000 timer hz=100
VANTHEOR kernel: scheduler ready threads=2
VANTHEOR thread A tick=1
VANTHEOR thread B tick=1
VANTHEOR thread B tick=2
VANTHEOR thread B tick=3
VANTHEOR thread B tick=4
VANTHEOR thread A tick=2
VANTHEOR thread A tick=3
VANTHEOR thread A tick=4
VANTHEOR kernel: preemption verified switches=6 a=4 b=3
VANTHEOR kernel: halt
```

本轮线程切换采用“中断陷阱帧即保存上下文”的方案：定时器分发器返回下一个线程的栈帧地址，汇编在 `mov rsp, rax` 后统一 `pop` 与 `iretq`。新线程由合成的初始陷阱帧启动，`IF=1` 因此可被抢占。当前范围为单核轮转，尚不含时间片记账、优先级、阻塞唤醒和多核。`thread_ticks` 按“作为当前线程收到定时器的次数”计数，因此 B 在一个时间片内打印 4 行时其计数为 3。

## 2026-12-07 VMware 启动内存验收

使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation（VMware Workstation 26.0.0 build-25388281），EFI、1 vCPU、256 MiB RAM、SATA 和文件型 COM1。常规及探针镜像分别启动。默认测试产物写入 `build/`，VMware 运行目录可通过 `VANTHEOR_VMWARE_OUTPUT` 指定。

```powershell
python tools/vantheor.py build
python tools/vantheor.py vmware-test
```

| 验收 | 实测结果 |
| --- | --- |
| 宿主回归 | 17 项通过，含 6 项页帧分配器测试，覆盖边界、空洞、耗尽、释放重用和拒绝重叠注册 |
| 独立页表 | 常规版与探针版均在 `CR3=0x100000` 上继续执行，页表占用 118 个 4 KiB 页帧。通过 CR3、WP 和 NX 寄存器回读 |
| 页帧池 | 最终测试运行中有 56,837 个可管理页帧，自检后剩余 56,719 个，差额与页表页数一致。分配的两个物理页可独立写入，释放后可重用 |
| 保护页 | 四个栈保护页的页表项均缺失。探针版读取 IST2 的实际保护页触发向量 14，`CR2=0x204E000`，错误码 `0`，进入 IST2 并恢复 |
| 启动回归 | 新页表生效后，原 `INT3` 和缺页探针依旧通过，两个构建最终都在 `halt` 停驻 |
| 静态检查 | `cargo fmt --all -- --check` 和裸机常规、全功能 `cargo clippy -D warnings` 通过 |

最终实测位置为 `VMware 安装目录下的 VANTHEOR-OS-tests/run-h36jsv46\`。常规和探针的串口分别保存在 `release\vantheor.serial.log` 与 `exceptions\vantheor.serial.log`。两台 VM 在验证后关机。地址和可管理页数取决于构建布局及固件内存图。

```text
VANTHEOR kernel: own CR3=0x0000000000100000 tables=118
VANTHEOR kernel: frames verified usable=56837 free=56719
VANTHEOR kernel: page permissions verified guards=4 ist2_guard=0x000000000204e000
VANTHEOR kernel: stack guard #PF vector=14 rip=0x0000000002000a43 error=0x0 cr2=0x000000000204e000 ist=2 verified
VANTHEOR kernel: guard probe returned
VANTHEOR kernel: halt
```

当前内存验收范围为单核的启动分配与 4 KiB 恒等映射。通用内核堆、APIC 硬件中断和基础调度仍待完成。

## 2026-12-07 VMware 描述符与异常验收

本轮使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation，版本为 VMware Workstation 26.0.0 build-25388281。配置为 x86_64 EFI、1 vCPU、256 MiB RAM、SATA 磁盘和输出到文件的 COM1。开发镜像使用未启用 Secure Boot 的测试虚拟机。Python 将 raw GPT 镜像原样复制为 VMDK 平面区段，并生成 VMDK 描述符和 VMX。

```powershell
python tools/vantheor.py build
python tools/vantheor.py vmware-test
```

| 检查 | 实测结果 |
| --- | --- |
| 宿主测试 | 11 项通过。6 项 Rust 测试，5 项 Python 测试，覆盖 ELF、启动 ABI、GPT/FAT32、VMDK 与 VMX |
| 普通内核 | UEFI 交接、自检、GDT/TSS/IDT 装载、正常停驻。固件内存图含 32 条描述符，共 57,063 个常规页 |
| 探针内核 `#BP` | 真实 `INT3` 进入向量 3，使用启动栈，校验陷阱帧并用 `iretq` 返回 |
| 探针内核 `#PF` | 实际内存读取进入向量 14，硬件错误码为 `0`，`CR2` 等于 `0x0000400000000000`。验证 IST2 栈范围并恢复执行 |
| 静态检查 | `cargo fmt --all -- --check` 以及常规、全功能裸机内核的 `cargo clippy -D warnings` 均通过 |

最后一轮串口记录保存在 `VMware 安装目录下的 VANTHEOR-OS-tests/run-xitrwd0s\release\vantheor.serial.log` 和 `VMware 安装目录下的 VANTHEOR-OS-tests/run-xitrwd0s\exceptions\vantheor.serial.log`。探针日志包含以下结果。

```text
VANTHEOR kernel: GDT TSS IDT installed
VANTHEOR kernel: #BP vector=3 rip=0x0000000002000aec error=0x0 stack=boot
VANTHEOR kernel: #PF vector=14 rip=0x0000000002000af7 error=0x0 cr2=0x0000400000000000 ist=2 verified
VANTHEOR kernel: exception probes passed
VANTHEOR kernel: halt
```

运行器以独立配置启动两台临时测试虚拟机。抵达 `halt` 后，`vmrun.exe` 关闭对应 VM，测试启动器等待 Workstation 关闭该标签页以释放锁。最后一轮两台 VM 均已关机，配置与日志保留在测试目录。原始镜像保存在项目的 `build/`。首个里程碑的 QEMU 日志保留作为历史基线。

双重故障和 NMI 的独立栈已配置，真实触发验收仍待进行。当前沿用固件页表，探针地址依赖 VMware 的开发虚拟机配置。常规内核保持 IF 为 0，后续增加自有页表、保护页和 IRQ 路由。

## 2026-12-07 首次独立启动基线

| 项目 | 本次环境 |
| --- | --- |
| 宿主系统 | Windows x64，NT 10.0.26300，Intel Core i5-14400F，10 核 16 逻辑处理器 |
| 初检可用空间 | 工作盘 D: 243.90 GiB，系统盘 C: 22.17 GiB |
| Rust | rustc/Cargo 1.100.1，Windows GNU 主机，客体目标 `x86_64-unknown-uefi` 和 `x86_64-unknown-none` |
| LLVM | Rust 自带 LLVM/LLD 23.1.5。GNU 宿主测试指定 LLD 以支持工作目录中的中文路径 |
| C/C++ 与镜像工具 | PATH 初检未发现 MSVC、GCC、Clang、NASM 或独立 FAT/ISO 工具。MSVC 主机链接探针缺 `link.exe`。镜像由 Python 生成 |
| Python | 3.14.6 |
| QEMU | 11.1.4，Q35、TCG、1 vCPU、256 MiB RAM、VirtIO 块设备、COM1 |
| UEFI | QEMU 随附 EDK II，报告 UEFI 2.70。pflash 使用 `edk2-x86_64-code.fd` 与 `edk2-i386-vars.fd` |

## 复现命令

按 [README.md](README.md) 在项目根目录运行。构建工具会自动加载本次配置的 Windows 本地工具链。

```powershell
python tools/vantheor.py build
python tools/vantheor.py test
```

`python tools/vantheor.py run` 在终端显示串口并保持虚拟机运行，验证完毕可按 `Ctrl+C`。`test` 具有独立超时与退出检查。每个 QEMU 进程使用自己的磁盘和固件变量副本，自动测试的串口与 QEMU 自身输出写入 `build/`。

## 实测结果

| 检查 | 结果 |
| --- | --- |
| 格式与静态检查 | `cargo fmt --all -- --check` 通过。UEFI 引导器和启用自动退出功能的裸机内核通过 `cargo clippy`，警告视为错误 |
| Rust 宿主单元测试 | 6 项通过。ELF 装载规划 4 项，启动 ABI、描述符步长与内存范围覆盖 2 项 |
| Python 镜像测试 | 2 项通过。校验主备 GPT CRC、FAT32 两份 FAT 及两个启动文件的实际内容，验证失败写入保留已有镜像 |
| 产物格式 | `llvm-readobj` 确认为 PE32+ x86-64 EFI Application 与独立 ELF64 x86-64 `ET_EXEC`。内核含 3 个 `PT_LOAD` 段。`qemu-img` 确认为 64 MiB raw 镜像 |
| QEMU 正常构建 | `boot-release.serial.log` 依次记录加载器、固件退出、独立内核入口、自检和 `halt`。虚拟机保持运行，由测试进程收尾 |
| QEMU 自动退出构建 | `boot-debug-exit.serial.log` 包含相同启动序列。测试内核通过 `isa-debug-exit` 使 QEMU 返回 `33` |
| QEMU 缺少内核 | `boot-missing-kernel.serial.log` 报 `open kernel`、`EFI_NOT_FOUND`，未继续装载或交接 |
| QEMU 损坏 ELF | `boot-invalid-elf.serial.log` 报 `invalid ELF: InvalidHeader`，未继续装载或交接 |

正常构建串口实录节选如下。描述符数量和常规页数由当次固件内存图计算，会随虚拟硬件和固件改变。

```text
VANTHEOR loader: UEFI x86_64
VANTHEOR loader: ELF loaded
VANTHEOR loader: entry=0x0000000002000000 image_end=0x0000000002005000
VANTHEOR loader: ExitBootServices OK
VANTHEOR kernel: entry x86_64
VANTHEOR kernel: stack and CPU flags verified
VANTHEOR kernel: ELF data and BSS verified
VANTHEOR kernel: boot ABI v1 map descriptors=103 conventional pages=52817
VANTHEOR kernel: boot checks passed
VANTHEOR kernel: halt
```

## 已处理的构建与启动问题

- 此 OVMF 配置拒绝在 `0x01000000` 分配内核页，返回 `EFI_NOT_FOUND`。重链接到 `0x02000000` 后完成固件交接，最终内存图覆盖自检通过。固定地址仍是当前原型的硬件约束。[UEFI AllocatePages](https://uefi.org/specs/UEFI/2.11/07_Services_Boot_Services.html#efi-boot-services-allocatepages)
- 此版 Windows QEMU 在带中文的绝对路径中创建自动快照时失败。启动工具改为在工作区内创建短文件名副本，并使用相对路径打开镜像、固件和日志。
- 自动退出设备使用 QEMU 的关机请求传递状态码。移除暂停关机选项后，测试构建能将退出码 `33` 交给宿主程序。[QEMU 启动参数](https://www.qemu.org/docs/master/system/invocation.html) [QEMU 自动退出设备实现](https://gitlab.com/qemu-project/qemu/-/raw/master/hw/misc/debugexit.c)

当前证据覆盖本机 QEMU/OVMF 配置。真实主板、其他固件、多核、异常、运行时内存分配、调度、系统服务、桌面与性能指标需按后续里程碑独立验收。
