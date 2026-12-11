//! Yaoyan: an original Chinese programming language, its bytecode compiler and
//! virtual machine.
//!
//! Yaoyan is written the way Chinese prose is written. A program is a sequence
//! of sentences; each one ends with `。`, blocks open with `：` and close with
//! `至此 。`, text sits in `「」`, remarks sit in `（…）`, and integers are
//! Chinese numerals. There are no braces, semicolons, parentheses or equals
//! signs, and no Latin letters anywhere in the surface language.
//!
//! ```text
//! （爻言的样例：算阶乘并说出来）
//! 立 阶乘 之 事 ， 需 数 ， 如此 办 ：
//!   倘若 数 不大于 一 ：
//!     答 以 一 。
//!   否则 ：
//!     答 以 数 乘 以 数 减 一 问 阶乘 。
//!   至此 。
//! 办 毕 。
//! 言 「阶乘 」 加 以 以 五 问 阶乘 问 转文 。
//! ```
//!
//! Sentence shapes:
//!
//! ```text
//! 定 名字 为 表达式 。                        定义
//! 改 名字 为 表达式 。                        改值
//! 言 表达式 。                                说出一行
//! 答 以 表达式 。                             回答
//! 倘若 条件 ： … 否则 ： … 至此 。            分支
//! 但凡 条件 尚 立 ， 便 反复 如此 ： … 至此 。 循环
//! 试 ： … 倘若 失 以 因 ： … 至此 。          接住运行期错误
//! 立 名字 之 事 ， 需 甲 、 乙 ， 如此 办 ： … 办 毕 。   立一件事
//! 外传 立 … / 外传 定 … / 外传 物 …           交给别的书
//! 取 「路径」 之 书 为 别名 。                取一本书来
//! 以 式 、 式 问 名字                          请一件事
//! 别名 之 名字                                书里的东西
//! 物 点 有 横 、 纵 。                        声明一种物
//! 造 点 ， 横 三 ， 纵 四                    按声明顺序造一个物
//! 造 别名 之 点 ， 横 三 ， 纵 四            照别处公开的物来造
//! 甲 之 横 / 改 甲 之 横 为 五 。             取/存物的字段
//! ```
//!
//! Values are integers, text, lists, records (`物`), errors, `空` and `未定`.
//! Records are shared: a task may update the fields of the record it was handed.
//! Errors are values too — `错误` wraps a reason and `是错`/`错因` inspect it —
//! so a task reports failure by answering one instead of throwing. Failures the
//! machine itself detects (division by zero, an index out of range, a wrong
//! type) stop the program unless a `试` block covers the step; then the stack
//! unwinds to that block and the reason arrives in its `因` as an error value.
//! `未定` is the
//! third truth value: `且`/`或`/`非` follow three-valued (Kleene) logic, and a
//! condition counts as satisfied only when it is decided and true, so `未定`
//! takes the `否则` path. The machine is still binary — UTF-8 text, one-byte
//! opcodes, 64-bit integers — because no ternary hardware exists for x86-64;
//! the third value lives in the language, where prose needs it. Bitwise work is
//! spelled with words as well: `位与 位或 位异或 左移 右移 位非`.
//!
//! Programs compile to real bytecode: one opcode byte followed by little-endian
//! operands ([`bytecode`]). The VM executes that byte array; it never walks the
//! syntax tree. Host services (console output, ticks, exit, file read, program
//! arguments) cross [`abi`], the Yaoyan system-call boundary.
//!
//! The machine layer is part of the language, not a library: `以 地址 、 宽 问
//! 读内存`, `以 地址 、 值 、 宽 问 写内存`, `以 口 、 宽 问 读端口`,
//! `以 口 、 值 、 宽 问 写端口`, `问 开中断`, `问 关中断`,
//! `以 描述符 问 装中断表` and `问 停机` reach physical memory, device registers,
//! port I/O and the CPU's own interrupt control through [`Host`]. Pointers are
//! integer addresses. A host that owns no hardware answers those calls with an
//! error instead of pretending they worked.
//!
//! The same bytecode can also become machine code. [`machine`] lowers a
//! [`compile`]d program to x86-64 instructions (integer arithmetic, comparison,
//! bitwise work, branches, loops, task calls including recursion, module globals
//! and the machine layer); [`elf`] wraps that code in an ELF64 image laid out the
//! way the Vantheor loader expects, so a Yaoyan program can be the thing the CPU
//! starts executing. Text, lists, records, errors and `未定` still need a runtime,
//! so the machine backend refuses them by name instead of approximating.
//!
//! Modules are linked at compile time. `取 「路径」 之 书 为 别名 。` asks the
//! [`Loader`] for another Yaoyan source file; `外传` marks the declarations that
//! module exports, records included: `外传 物` lets other files build that record
//! with `造 别名 之 物名 ， …`. There is no dynamic module loading at run time.
//!
//! The implementation is allocation based and `no_std + alloc`, so the same
//! compiler and VM run in a host test and inside the Vantheor kernel.

#![no_std]

extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod abi;
pub mod bytecode;
mod compiler;
pub mod elf;
pub mod format;
mod lexer;
pub mod machine;
pub mod numeral;
mod parser;
pub mod runtime;
mod vm;

pub use compiler::{CompileError, Loader, MapLoader, compile, compile_source};
pub use format::{FormatError, decode, disassemble, encode};
pub use lexer::is_keyword;
pub use numeral::{number_text, parse_number};
pub use runtime::Runtime;
pub use vm::{CaptureHost, Host, MAX_STEPS, RunOutcome, RuntimeError, Value, Vm};

#[cfg(test)]
mod tests;
