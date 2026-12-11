//! On-disk bytecode container for linked Yaoyan programs.
//!
//! A container stores everything [`crate::bytecode::Program`] needs to run:
//! the function table, string constants and instruction bytes. The layout is
//! deliberately simple and little-endian so the kernel, the host test harness
//! and the `yaoc` command-line compiler read the same bytes.
//!
//! ```text
//! magic     9 bytes  "爻言码" in UTF-8
//! version   u16      container version, currently 2
//! entry     u32      entry function index
//! globals   u32      module global slot count
//! functions u32      function count
//! constants u32      string constant count
//! code      u32      instruction byte count
//! functions ...
//!   name_len u16, name bytes, params u32, slots u32, entry u32
//! constants ...
//!   len u32, bytes
//! code      raw instruction bytes
//! ```

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use crate::bytecode::{self, Function, Program};

/// Container magic bytes: `爻言码` written in UTF-8.
pub const MAGIC: [u8; 9] = [231, 136, 187, 232, 168, 128, 231, 160, 129];
/// Current container version.
pub const VERSION: u16 = 2;

/// A container encoding or decoding failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatError {
    /// The file does not begin with [`MAGIC`].
    BadMagic,
    /// The version word is not supported.
    UnsupportedVersion(u16),
    /// The file ended before a declared field.
    Truncated(&'static str),
    /// A length does not fit the field that must store it.
    Overflow,
    /// A name is not valid UTF-8.
    InvalidText,
    /// A table index points outside the decoded data.
    InvalidIndex(&'static str),
}

impl fmt::Display for FormatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormatError::BadMagic => formatter.write_str("不是爻言字节码容器（魔数不匹配）"),
            FormatError::UnsupportedVersion(version) => {
                write!(formatter, "不支持的爻言容器版本 {version}")
            }
            FormatError::Truncated(what) => write!(formatter, "容器被截断：{what}"),
            FormatError::Overflow => formatter.write_str("容器字段超出可表示范围"),
            FormatError::InvalidText => formatter.write_str("容器文本不是 UTF-8"),
            FormatError::InvalidIndex(what) => write!(formatter, "容器索引无效：{what}"),
        }
    }
}

impl core::error::Error for FormatError {}

/// Encodes a linked program into a byte container.
pub fn encode(program: &Program) -> Result<Vec<u8>, FormatError> {
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC);
    push_u16(&mut out, VERSION);
    push_u32(&mut out, program.entry);
    push_u32(&mut out, to_u32(program.globals)?);
    push_u32(&mut out, to_u32(program.functions.len())?);
    push_u32(&mut out, to_u32(program.constants.len())?);
    push_u32(&mut out, to_u32(program.code.len())?);

    for function in &program.functions {
        let name = function.name.as_bytes();
        let length = u16::try_from(name.len()).map_err(|_| FormatError::Overflow)?;
        push_u16(&mut out, length);
        out.extend_from_slice(name);
        push_u32(&mut out, function.params);
        push_u32(&mut out, function.slots);
        push_u32(&mut out, function.entry);
    }

    for constant in &program.constants {
        push_u32(&mut out, to_u32(constant.len())?);
        out.extend_from_slice(constant.as_bytes());
    }

    out.extend_from_slice(&program.code);
    Ok(out)
}

/// Decodes and validates a byte container.
pub fn decode(bytes: &[u8]) -> Result<Program, FormatError> {
    let mut reader = Reader::new(bytes);
    if reader.take(MAGIC.len(), "魔数")? != MAGIC {
        return Err(FormatError::BadMagic);
    }
    let version = reader.u16("版本")?;
    if version != VERSION {
        return Err(FormatError::UnsupportedVersion(version));
    }
    let entry = reader.u32("入口")?;
    let globals = reader.u32("全局槽数")? as usize;
    let function_count = reader.u32("函数数")? as usize;
    let constant_count = reader.u32("常量数")? as usize;
    let code_length = reader.u32("代码长度")? as usize;

    let mut functions = Vec::with_capacity(function_count);
    for _ in 0..function_count {
        let length = reader.u16("函数名长度")? as usize;
        let name = core::str::from_utf8(reader.take(length, "函数名")?)
            .map_err(|_| FormatError::InvalidText)?
            .to_string();
        let params = reader.u32("函数参数数")?;
        let slots = reader.u32("函数槽数")?;
        let entry = reader.u32("函数入口")?;
        if params > slots {
            return Err(FormatError::InvalidIndex("函数参数数超过槽数"));
        }
        functions.push(Function {
            name,
            params,
            slots,
            entry,
        });
    }

    let mut constants = Vec::with_capacity(constant_count);
    for _ in 0..constant_count {
        let length = reader.u32("常量长度")? as usize;
        let text = core::str::from_utf8(reader.take(length, "常量")?)
            .map_err(|_| FormatError::InvalidText)?
            .to_string();
        constants.push(text);
    }

    let code = reader.take(code_length, "代码")?.to_vec();
    if reader.remaining() != 0 {
        return Err(FormatError::InvalidIndex("代码之后还有多余字节"));
    }
    if functions.is_empty() {
        return Err(FormatError::InvalidIndex("容器内没有函数"));
    }
    if entry as usize >= functions.len() {
        return Err(FormatError::InvalidIndex("入口函数"));
    }
    let code_len = code.len() as u32;
    if functions.iter().any(|function| function.entry > code_len) {
        return Err(FormatError::InvalidIndex("函数入口偏移"));
    }

    Ok(Program {
        functions,
        code,
        constants,
        globals,
        entry,
    })
}

/// Human-readable disassembly of a linked program.
///
/// Functions are listed in byte-offset order so the output doubles as a map of
/// the shared instruction array.
pub fn disassemble(program: &Program) -> String {
    let mut order: Vec<usize> = (0..program.functions.len()).collect();
    order.sort_by_key(|index| program.functions[*index].entry);

    let mut text = String::new();
    text.push_str(&format!(
        "※ 爻言字节码 版本={VERSION} 函数={} 常量={} 全局={} 代码={} 字节\n",
        program.functions.len(),
        program.constants.len(),
        program.globals,
        program.code.len()
    ));
    for (position, index) in order.iter().enumerate() {
        let function = &program.functions[*index];
        let end = order
            .get(position + 1)
            .map(|next| program.functions[*next].entry as usize)
            .unwrap_or(program.code.len());
        text.push_str(&format!(
            "\n事 {} 参数={} 槽={} 入口={}\n",
            function.name, function.params, function.slots, function.entry
        ));
        let mut ip = function.entry as usize;
        let end = end.min(program.code.len());
        while ip < end {
            let start = ip;
            let opcode = program.code[ip];
            ip += 1;
            match operand_len(opcode) {
                Some(width) => {
                    let available = (ip + width).min(end);
                    let operand = &program.code[ip..available];
                    ip += width;
                    text.push_str(&format!("  {start:04}: "));
                    text.push_str(&format_instruction(program, opcode, operand));
                    text.push('\n');
                }
                None => {
                    text.push_str(&format!("  字节 {opcode}\n"));
                }
            }
        }
    }
    text
}

fn format_instruction(program: &Program, opcode: u8, operand: &[u8]) -> String {
    let name = opcode_name(opcode).unwrap_or("未知");
    match opcode {
        bytecode::PUSH_INT if operand.len() == 8 => {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(operand);
            format!("{name} {}", i64::from_le_bytes(bytes))
        }
        bytecode::PUSH_STR if operand.len() == 4 => {
            let index = u32::from_le_bytes([operand[0], operand[1], operand[2], operand[3]]);
            let text = program
                .constants
                .get(index as usize)
                .map(|text| quoted(text))
                .unwrap_or_else(|| String::from("越界"));
            format!("{name} {index} ， {text}")
        }
        bytecode::CALL if operand.len() == 4 => {
            let index = u32::from_le_bytes([operand[0], operand[1], operand[2], operand[3]]);
            let target = program
                .functions
                .get(index as usize)
                .map(|function| function.name.as_str())
                .unwrap_or("越界");
            format!("{name} {index} ， {target}")
        }
        bytecode::JUMP | bytecode::JUMP_IF_FALSE if operand.len() == 4 => {
            let target = u32::from_le_bytes([operand[0], operand[1], operand[2], operand[3]]);
            format!("{name} {target}")
        }
        bytecode::RECORD_NEW if operand.len() == 8 => {
            let index = u32::from_le_bytes([operand[0], operand[1], operand[2], operand[3]]);
            let count = u32::from_le_bytes([operand[4], operand[5], operand[6], operand[7]]);
            let text = program
                .constants
                .get(index as usize)
                .map(|text| quoted(text))
                .unwrap_or_else(|| String::from("越界"));
            format!("{name} {index} ， {text} ， {count}")
        }
        bytecode::SET_HANDLER if operand.len() == 8 => {
            let target = u32::from_le_bytes([operand[0], operand[1], operand[2], operand[3]]);
            let slot = u32::from_le_bytes([operand[4], operand[5], operand[6], operand[7]]);
            format!("{name} {target} ， {slot}")
        }
        bytecode::FIELD_GET | bytecode::FIELD_SET if operand.len() == 4 => {
            let index = u32::from_le_bytes([operand[0], operand[1], operand[2], operand[3]]);
            let text = program
                .constants
                .get(index as usize)
                .map(|text| quoted(text))
                .unwrap_or_else(|| String::from("越界"));
            format!("{name} {index} ， {text}")
        }
        bytecode::LOAD
        | bytecode::STORE
        | bytecode::LOAD_GLOBAL
        | bytecode::STORE_GLOBAL
            if operand.len() == 4 =>
        {
            let slot = u32::from_le_bytes([operand[0], operand[1], operand[2], operand[3]]);
            format!("{name} {slot}")
        }
        _ => {
            let mut text = String::from(name);
            for byte in operand {
                text.push_str(&format!(" {byte}"));
            }
            text
        }
    }
}

fn quoted(text: &str) -> String {
    let mut out = String::from("「");
    for character in text.chars() {
        match character {
            '」' => out.push_str("』"),
            '\n' => out.push_str("〔换行〕"),
            '\t' => out.push_str("〔制表〕"),
            '\r' => out.push_str("〔回车〕"),
            other => out.push(other),
        }
    }
    out.push('」');
    out
}

/// Mnemonic for an opcode, or `None` for an unknown byte.
pub fn opcode_name(opcode: u8) -> Option<&'static str> {
    Some(match opcode {
        bytecode::PUSH_INT => "推整",
        bytecode::PUSH_STR => "推文",
        bytecode::PUSH_UNIT => "推空",
        bytecode::LOAD => "载",
        bytecode::STORE => "存",
        bytecode::LOAD_GLOBAL => "载全",
        bytecode::STORE_GLOBAL => "存全",
        bytecode::POP => "弃",
        bytecode::ADD => "加",
        bytecode::SUB => "减",
        bytecode::MUL => "乘",
        bytecode::DIV => "除",
        bytecode::MOD => "余",
        bytecode::NEG => "负",
        bytecode::EQ => "等",
        bytecode::NE => "不等",
        bytecode::LT => "小于",
        bytecode::LE => "不大于",
        bytecode::GT => "大于",
        bytecode::GE => "不小于",
        bytecode::NOT => "非",
        bytecode::AND => "且",
        bytecode::OR => "或",
        bytecode::JUMP => "跳",
        bytecode::JUMP_IF_FALSE => "若不",
        bytecode::CALL => "调",
        bytecode::RETURN => "返",
        bytecode::SAY => "言",
        bytecode::TO_TEXT => "转文",
        bytecode::TICKS => "此刻",
        bytecode::EXIT => "退出",
        bytecode::HALT => "止",
        bytecode::LIST_NEW => "建列",
        bytecode::LIST_PUSH => "增项",
        bytecode::LIST_GET => "取项",
        bytecode::LIST_SET => "存项",
        bytecode::LIST_JOIN => "连",
        bytecode::BYTE_AT => "字节",
        bytecode::SLICE => "截段",
        bytecode::CHAR => "取字",
        bytecode::PARSE_INT => "认数",
        bytecode::LEN => "长度",
        bytecode::READ_FILE => "读文",
        bytecode::ARG => "取参",
        bytecode::PUSH_UNSURE => "推疑",
        bytecode::IS_NUMBER => "是数",
        bytecode::BAND => "位与",
        bytecode::BOR => "位或",
        bytecode::BXOR => "位异或",
        bytecode::SHL => "左移",
        bytecode::SHR => "右移",
        bytecode::BNOT => "位非",
        bytecode::BUFFER_TEXT => "缓冲转文",
        bytecode::RECORD_NEW => "造物",
        bytecode::FIELD_GET => "取物",
        bytecode::FIELD_SET => "存物",
        bytecode::ERROR_NEW => "造错",
        bytecode::ERROR_IS => "是错",
        bytecode::ERROR_TEXT => "错因",
        bytecode::SET_HANDLER => "设护",
        bytecode::POP_HANDLER => "撤护",
        bytecode::MEM_READ => "读内存",
        bytecode::MEM_WRITE => "写内存",
        bytecode::PORT_IN => "读端口",
        bytecode::PORT_OUT => "写端口",
        bytecode::INT_ON => "开中断",
        bytecode::INT_OFF => "关中断",
        bytecode::LOAD_IDT => "装中断表",
        bytecode::MACHINE_HALT => "停机",
        _ => return None,
    })
}

/// Operand byte count for an opcode, or `None` when the opcode is unknown.
pub fn operand_len(opcode: u8) -> Option<usize> {
    Some(match opcode {
        bytecode::PUSH_INT => 8,
        bytecode::PUSH_STR
        | bytecode::LOAD
        | bytecode::STORE
        | bytecode::LOAD_GLOBAL
        | bytecode::STORE_GLOBAL
        | bytecode::JUMP
        | bytecode::JUMP_IF_FALSE
        | bytecode::CALL => 4,
        bytecode::PUSH_UNIT
        | bytecode::POP
        | bytecode::ADD
        | bytecode::SUB
        | bytecode::MUL
        | bytecode::DIV
        | bytecode::MOD
        | bytecode::NEG
        | bytecode::EQ
        | bytecode::NE
        | bytecode::LT
        | bytecode::LE
        | bytecode::GT
        | bytecode::GE
        | bytecode::NOT
        | bytecode::AND
        | bytecode::OR
        | bytecode::RETURN
        | bytecode::SAY
        | bytecode::TO_TEXT
        | bytecode::TICKS
        | bytecode::EXIT
        | bytecode::HALT
        | bytecode::LIST_NEW
        | bytecode::LIST_PUSH
        | bytecode::LIST_GET
        | bytecode::LIST_SET
        | bytecode::LIST_JOIN
        | bytecode::BYTE_AT
        | bytecode::SLICE
        | bytecode::CHAR
        | bytecode::PARSE_INT
        | bytecode::LEN
        | bytecode::READ_FILE
        | bytecode::ARG
        | bytecode::PUSH_UNSURE
        | bytecode::IS_NUMBER
        | bytecode::BAND
        | bytecode::BOR
        | bytecode::BXOR
        | bytecode::SHL
        | bytecode::SHR
        | bytecode::BNOT
        | bytecode::BUFFER_TEXT
        | bytecode::POP_HANDLER
        | bytecode::MEM_READ
        | bytecode::MEM_WRITE
        | bytecode::PORT_IN
        | bytecode::PORT_OUT
        | bytecode::INT_ON
        | bytecode::INT_OFF
        | bytecode::LOAD_IDT
        | bytecode::MACHINE_HALT => 0,
        bytecode::RECORD_NEW | bytecode::SET_HANDLER => 8,
        bytecode::FIELD_GET | bytecode::FIELD_SET => 4,
        bytecode::ERROR_NEW | bytecode::ERROR_IS | bytecode::ERROR_TEXT => 0,
        _ => return None,
    })
}

fn to_u32(value: usize) -> Result<u32, FormatError> {
    u32::try_from(value).map_err(|_| FormatError::Overflow)
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    fn take(&mut self, count: usize, what: &'static str) -> Result<&'a [u8], FormatError> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(FormatError::Truncated(what))?;
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or(FormatError::Truncated(what))?;
        self.position = end;
        Ok(slice)
    }

    fn u16(&mut self, what: &'static str) -> Result<u16, FormatError> {
        let bytes = self.take(2, what)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self, what: &'static str) -> Result<u32, FormatError> {
        let bytes = self.take(4, what)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Program {
        Program {
            functions: alloc::vec![
                Function {
                    name: String::from("内存 之 始"),
                    params: 0,
                    slots: 0,
                    entry: 0,
                },
                Function {
                    name: String::from("内存 之 翻倍"),
                    params: 1,
                    slots: 2,
                    entry: 12,
                },
            ],
            code: alloc::vec![
                bytecode::PUSH_INT,
                42,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                bytecode::SAY,
                bytecode::HALT,
                0,
                bytecode::LOAD,
                0,
                0,
                0,
                0,
                bytecode::RETURN,
            ],
            constants: alloc::vec![String::from("hello")],
            globals: 1,
            entry: 0,
        }
    }

    #[test]
    fn container_round_trips() {
        let program = sample();
        let bytes = encode(&program).expect("encode");
        let decoded = decode(&bytes).expect("decode");
        assert_eq!(decoded.entry, program.entry);
        assert_eq!(decoded.globals, program.globals);
        assert_eq!(decoded.code, program.code);
        assert_eq!(decoded.constants, program.constants);
        assert_eq!(decoded.functions.len(), program.functions.len());
        for (left, right) in decoded.functions.iter().zip(&program.functions) {
            assert_eq!(left.name, right.name);
            assert_eq!(left.params, right.params);
            assert_eq!(left.slots, right.slots);
            assert_eq!(left.entry, right.entry);
        }
        assert_eq!(encode(&decoded).expect("re-encode"), bytes);
    }

    #[test]
    fn bad_magic_is_rejected() {
        let mut bytes = encode(&sample()).expect("encode");
        bytes[0] = b'X';
        assert_eq!(decode(&bytes).unwrap_err(), FormatError::BadMagic);
    }

    #[test]
    fn unsupported_version_is_rejected() {
        let mut bytes = encode(&sample()).expect("encode");
        bytes[9] = 9;
        bytes[10] = 0;
        assert_eq!(decode(&bytes).unwrap_err(), FormatError::UnsupportedVersion(9));
    }

    #[test]
    fn truncation_is_rejected() {
        let bytes = encode(&sample()).expect("encode");
        assert!(matches!(
            decode(&bytes[..bytes.len() - 1]).unwrap_err(),
            FormatError::Truncated(_)
        ));
        assert!(matches!(
            decode(&bytes[..4]).unwrap_err(),
            FormatError::Truncated(_)
        ));
    }

    #[test]
    fn disassembly_names_opcodes_and_constants() {
        let text = disassemble(&sample());
        assert!(text.contains("事 内存 之 始"));
        assert!(text.contains("推整 42"));
        assert!(text.contains("言"));
        assert!(text.contains("止"));
        assert!(text.contains("事 内存 之 翻倍"));
        assert!(text.contains("载 0"));
    }
}
