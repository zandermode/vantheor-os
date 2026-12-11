# Vantheor 系统服务

Phase 2 从用户态服务管理器、进程服务和 VFS 开始，在原生能力与 IPC 建立后接入设备、网络、身份、音频、输入和软件包服务。服务以版本化端点与内核对象交互，协议草案见 [原生 ABI](../docs/native-abi.md)。

当前已落地的只是内核态启动期服务表：[`crates/service`](../crates/service) 负责依赖拓扑排序、优先级裁决、失败与阻塞联动、状态计数，[`kernel/src/services.rs`](../kernel/src/services.rs) 按 `memory` → `ipc` → `vfs` → `sched` → `gfx` → `wm` 注册并启动这 6 个服务，每个启动钩子重新读取子系统自身状态，结果写进启动审计账本。用户态服务管理器（手动启动/停止/重启、守护式重启监督、每服务权限与资源配额、版本化端点）仍未实现。
