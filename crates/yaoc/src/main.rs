//! `yaoc`：爻言（Yaoyan）语言命令行编译器。
//!
//! ```text
//! yaoc 生成   <源文件.爻文> [产物.爻码]
//! yaoc 运行   <源文件.爻文> [参数...]
//! yaoc 检查   <源文件.爻文>
//! yaoc 反汇编 <源文件.爻文|容器.爻码>
//! yaoc 原生   <源文件.爻文> [产物.爻像]
//! yaoc 自举   [编译器源文件] [示例源文件]
//! ```
//!
//! `生成` 写出 [`vantheor_yaoyan::format`] 字节码容器，`运行` 直接执行源码，
//! `检查` 只做编译检查，`反汇编` 打印反汇编，`原生` 把同一份字节码交给
//! 机器码后端并写成 ELF64 映像，`自举` 用爻言自己写的编译器编译它自己并验证
//! 固定点。源文件、容器与映像的扩展名都是中文。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use vantheor_yaoyan::bytecode::Program;
use vantheor_yaoyan::format::{self, MAGIC};
use vantheor_yaoyan::{Host, Loader, Vm, compile, elf, machine};

/// 自举时给使用爻言写的编译器更高的指令预算。
const STEP_LIMIT: u64 = 400_000_000;
/// 仓库内自举编译器的默认路径。
const SELFHOST: &str = "lang/selfhost/compiler.爻文";
/// 源码扩展名。
const SOURCE_EXTENSION: &str = "爻文";
/// 字节码容器扩展名。
const CONTAINER_EXTENSION: &str = "爻码";
/// 原生映像扩展名。
const NATIVE_EXTENSION: &str = "爻像";

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("爻言：错误：{message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let mut arguments = env::args().skip(1);
    let Some(command) = arguments.next() else {
        print!("{}", usage());
        return Ok(ExitCode::SUCCESS);
    };
    match command.as_str() {
        "生成" => build(arguments),
        "运行" => execute(arguments),
        "检查" => check(arguments),
        "反汇编" => disasm(arguments),
        "原生" => native(arguments),
        "自举" => bootstrap(arguments),
        "帮助" => {
            print!("{}", usage());
            Ok(ExitCode::SUCCESS)
        }
        "版本" => {
            println!("爻言 {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("未知的命令 `{other}`\n\n{}", usage())),
    }
}

fn build(mut arguments: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let input = arguments
        .next()
        .ok_or_else(|| format!("生成 需要一个 .{SOURCE_EXTENSION} 源文件"))?;
    let input = PathBuf::from(input);
    let output = arguments.next().map(PathBuf::from);
    if arguments.next().is_some() {
        return Err(String::from("生成 只接受源文件和可选的产物路径"));
    }
    let program = compile_file(&input)?;
    let bytes = format::encode(&program).map_err(|error| error.to_string())?;
    let output = output.unwrap_or_else(|| input.with_extension(CONTAINER_EXTENSION));
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
    }
    fs::write(&output, &bytes).map_err(|error| format!("{}: {error}", output.display()))?;
    println!(
        "已生成 {} 字节={} 函数={} 常量={} 全局={} 代码={}",
        output.display(),
        bytes.len(),
        program.functions.len(),
        program.constants.len(),
        program.globals,
        program.code.len()
    );
    Ok(ExitCode::SUCCESS)
}

fn execute(mut arguments: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let input = arguments.next().ok_or_else(|| {
        format!("运行 需要一个 .{SOURCE_EXTENSION} 或 .{CONTAINER_EXTENSION} 文件")
    })?;
    let args: Vec<String> = arguments.collect();
    // `run` accepts both source and a compiled container: the magic decides.
    let path = Path::new(&input);
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let program = if bytes.starts_with(&MAGIC) {
        format::decode(&bytes).map_err(|error| error.to_string())?
    } else {
        let source = String::from_utf8(bytes)
            .map_err(|_| format!("{}: 源码不是 UTF-8", path.display()))?;
        let mut loader = DiskLoader::new(base_directory(path));
        compile(&source_name(path), &source, &mut loader).map_err(|error| error.to_string())?
    };
    let mut host = DiskHost::new(args);
    let outcome = Vm::with_step_limit(program, STEP_LIMIT)
        .run(&mut host)
        .map_err(|error| error.to_string())?;
    for line in &host.lines {
        println!("{line}");
    }
    eprintln!(
        "爻言：状态={} 步数={} 主动退出={}",
        outcome.status, outcome.steps, outcome.exited
    );
    Ok(ExitCode::from(outcome.status.clamp(0, 255) as u8))
}

fn check(mut arguments: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let input = arguments
        .next()
        .ok_or_else(|| format!("检查 需要一个 .{SOURCE_EXTENSION} 源文件"))?;
    if arguments.next().is_some() {
        return Err(String::from("检查 只接受一个文件"));
    }
    let program = compile_file(Path::new(&input))?;
    println!(
        "已通过 {} 函数={} 常量={} 全局={} 代码={}",
        input,
        program.functions.len(),
        program.constants.len(),
        program.globals,
        program.code.len()
    );
    Ok(ExitCode::SUCCESS)
}

fn disasm(mut arguments: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let input = arguments.next().ok_or_else(|| {
        format!("反汇编 需要一个 .{SOURCE_EXTENSION} 或 .{CONTAINER_EXTENSION} 文件")
    })?;
    if arguments.next().is_some() {
        return Err(String::from("反汇编 只接受一个文件"));
    }
    let path = Path::new(&input);
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let program = if bytes.starts_with(&MAGIC) {
        format::decode(&bytes).map_err(|error| error.to_string())?
    } else {
        let source = String::from_utf8(bytes)
            .map_err(|_| format!("{}: 源码不是 UTF-8", path.display()))?;
        let mut loader = DiskLoader::new(base_directory(path));
        compile(&source_name(path), &source, &mut loader).map_err(|error| error.to_string())?
    };
    print!("{}", format::disassemble(&program));
    Ok(ExitCode::SUCCESS)
}

/// 把源码编译成 x86-64 机器码并写成 ELF64 映像。
fn native(mut arguments: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let input = arguments
        .next()
        .ok_or_else(|| format!("原生 需要一个 .{SOURCE_EXTENSION} 源文件"))?;
    let input = PathBuf::from(input);
    let output = arguments.next().map(PathBuf::from);
    if arguments.next().is_some() {
        return Err(String::from("原生 只接受源文件和可选的产物路径"));
    }
    let program = compile_file(&input)?;
    let mut image = machine::compile(&program).map_err(|error| error.to_string())?;
    if image.needs_runtime() {
        return Err(format!(
            "`原生` 目前只写出纯整型映像：这个程序需要值运行时（机器码里 {} 个运行时调用点、{} 个字符串常量）。运行时表要到装载期才绑定，所以这里明确拒绝而不是生成一个跑不起来的映像。",
            image.runtime_calls(),
            image.constants().len()
        ));
    }
    let bytes = elf::encode(&mut image);
    let output = output.unwrap_or_else(|| input.with_extension(NATIVE_EXTENSION));
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
    }
    fs::write(&output, &bytes).map_err(|error| format!("{}: {error}", output.display()))?;
    println!(
        "已生成 {} 字节={} 机器码={} 全局={}",
        output.display(),
        bytes.len(),
        image.code().len(),
        image.globals()
    );
    Ok(ExitCode::SUCCESS)
}

/// 用仓库内爻言写成的编译器完成三级自举验证。
fn bootstrap(mut arguments: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let compiler = arguments
        .next()
        .unwrap_or_else(|| String::from(SELFHOST));
    let sample = arguments.next();
    let compiler_path = PathBuf::from(&compiler);
    let source = fs::read_to_string(&compiler_path)
        .map_err(|error| format!("{}: {error}", compiler_path.display()))?;

    // 第一级：宿主 Rust 编译器编译爻言写的编译器。
    let stage1 = compile(
        &source_name(&compiler_path),
        &source,
        &mut DiskLoader::new(base_directory(&compiler_path)),
    )
    .map_err(|error| error.to_string())?;
    println!(
        "第一级 函数={} 常量={} 代码={} 字节",
        stage1.functions.len(),
        stage1.constants.len(),
        stage1.code.len()
    );
    let first = run_collect(stage1, &[compiler.clone()])?;
    let bytes1 = hex_bytes(&first)?;
    let stage2 = format::decode(&bytes1).map_err(|error| error.to_string())?;
    let stage2_functions = stage2.functions.len();
    println!(
        "第二级 自编译产物 函数={} 字节={}",
        stage2_functions,
        bytes1.len()
    );

    // 第二级再编译同一份源码：字节必须与第一级逐字节相同。
    let second = run_collect(stage2, &[compiler.clone()])?;
    let bytes2 = hex_bytes(&second)?;
    if bytes1 != bytes2 {
        let differ = bytes1
            .iter()
            .zip(&bytes2)
            .position(|(left, right)| left != right);
        return Err(format!(
            "自举固定点失败：第一级 {} 字节，第二级 {} 字节，首个差异={:?}",
            bytes1.len(),
            bytes2.len(),
            differ
        ));
    }
    println!(
        "固定点成立 字节={} 函数={} 常量={}",
        bytes1.len(),
        stage2_functions,
        format::decode(&bytes1)
            .map_err(|error| error.to_string())?
            .constants
            .len()
    );

    // 第三级由自举产物编译：用它编译示例程序并与宿主编译结果比对运行输出。
    if let Some(sample) = sample {
        let stage3 = format::decode(&bytes2).map_err(|error| error.to_string())?;
        let sample_texts = run_collect(stage3, &[sample.clone()])?;
        let sample_bytes = hex_bytes(&sample_texts)?;
        let sample_program = format::decode(&sample_bytes).map_err(|error| error.to_string())?;
        let produced = run_collect(sample_program, &[])?;

        let expected_program = compile_file(Path::new(&sample))?;
        let expected = run_collect(expected_program, &[])?;
        if produced != expected {
            return Err(format!(
                "示例输出不一致：自举={produced:?} 宿主={expected:?}"
            ));
        }
        println!(
            "示例 {} 输出 {} 行，与宿主编译结果一致",
            sample,
            produced.len()
        );
        for line in &produced {
            println!("  {line}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_collect(program: Program, args: &[String]) -> Result<Vec<String>, String> {
    let mut host = DiskHost::new(args.to_vec());
    let outcome = Vm::with_step_limit(program, STEP_LIMIT)
        .run(&mut host)
        .map_err(|error| error.to_string())?;
    if outcome.status != 0 {
        return Err(format!("程序以状态 {} 结束", outcome.status));
    }
    Ok(host.lines)
}

fn hex_bytes(lines: &[String]) -> Result<Vec<u8>, String> {
    let mut digits = String::new();
    for line in lines {
        if line.starts_with('※') || line.is_empty() {
            continue;
        }
        digits.extend(line.chars().filter(|character| !character.is_whitespace()));
    }
    if digits.len() % 2 != 0 {
        return Err(format!("十六进制输出长度为奇数：{}", digits.len()));
    }
    let raw = digits.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len() / 2);
    let mut index = 0;
    while index < raw.len() {
        let high = hex_digit(raw[index])?;
        let low = hex_digit(raw[index + 1])?;
        bytes.push(high * 16 + low);
        index += 2;
    }
    Ok(bytes)
}

fn hex_digit(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        other => Err(format!("非十六进制字符 `{}`", other as char)),
    }
}

fn compile_file(input: &Path) -> Result<Program, String> {
    let source =
        fs::read_to_string(input).map_err(|error| format!("{}: {error}", input.display()))?;
    let mut loader = DiskLoader::new(base_directory(input));
    compile(&source_name(input), &source, &mut loader).map_err(|error| error.to_string())
}

fn source_name(path: &Path) -> String {
    path.display().to_string()
}

fn base_directory(input: &Path) -> PathBuf {
    input
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 从根源文件所在目录读取 `引` 模块。
struct DiskLoader {
    root: PathBuf,
}

impl DiskLoader {
    fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl Loader for DiskLoader {
    fn load(&mut self, path: &str) -> Result<String, String> {
        let relative = path.trim_start_matches(['/', '\\']);
        let candidate = self.root.join(relative);
        fs::read_to_string(&candidate).map_err(|error| format!("{}: {error}", candidate.display()))
    }
}

/// 记录输出、读取磁盘文件、暴露命令行参数。
struct DiskHost {
    lines: Vec<String>,
    args: Vec<String>,
    started: Instant,
}

impl DiskHost {
    fn new(args: Vec<String>) -> Self {
        Self {
            lines: Vec::new(),
            args,
            started: Instant::now(),
        }
    }
}

impl Host for DiskHost {
    fn out(&mut self, line: &str) -> Result<(), String> {
        self.lines.push(String::from(line));
        Ok(())
    }

    fn ticks(&mut self) -> u64 {
        self.started.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn read(&mut self, path: &str) -> Result<String, String> {
        fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))
    }

    fn arg(&mut self, index: usize) -> String {
        self.args.get(index).cloned().unwrap_or_default()
    }
}

fn usage() -> &'static str {
    "爻言编译器与字节码运行器\n\n\
     用法：\n\
     \x20 生成   <源文件.爻文> [产物.爻码]\n\
     \x20 运行   <源文件.爻文|容器.爻码> [参数...]\n\
     \x20 检查   <源文件.爻文>\n\
     \x20 反汇编 <源文件.爻文|容器.爻码>\n\
     \x20 原生   <源文件.爻文> [产物.爻像]\n\
     \x20 自举   [编译器源文件] [示例源文件]\n\
     \x20 版本\n"
}
