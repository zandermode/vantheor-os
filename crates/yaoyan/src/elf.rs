//! ELF64 images for the Vantheor boot path.
//!
//! A [`Image`] produced by [`crate::machine::compile`] becomes a static
//! executable the firmware loader already understands: `ET_EXEC`, `EM_X86_64`,
//! one executable segment at the kernel base and one writable segment for module
//! globals. The entry stub calls the Yaoyan entry task and then halts, so a
//! generated program ends by itself instead of returning into the loader.
//!
//! The layout follows the loader's contract in `bootloader/src/elf.rs`: the first
//! loadable segment starts exactly at [`BASE`], the entry lies inside the
//! executable segment's file range, no segment is both writable and executable,
//! and every segment stays inside the 64 MiB window above the base.

use alloc::vec::Vec;

use crate::machine::Image;

/// Address the UEFI loader maps and jumps to.
pub const BASE: u64 = 0x0200_0000;
/// Where the first byte of the code segment lands.
pub const CODE_OFFSET: u64 = 0x1000;
/// Where the writable globals block lands.
pub const DATA_OFFSET: u64 = 0x1_0000;
/// `call rel32`, `cli`, `hlt`, `jmp` back to the halt.
const STUB_LEN: usize = 9;
const ELF_HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;
const PT_LOAD: u32 = 1;
const PF_EXECUTE: u32 = 1;
const PF_WRITE: u32 = 2;
const PF_READ: u32 = 4;

/// Builds an ELF64 image and binds the globals block to its final address.
pub fn encode(image: &mut Image) -> Vec<u8> {
    image.bind_globals(BASE + DATA_OFFSET);

    let mut code = Vec::with_capacity(STUB_LEN + image.code().len());
    let entry = CODE_OFFSET as usize + STUB_LEN + image.entry();
    let relative = entry as i64 - (CODE_OFFSET as usize + 5) as i64;
    // call <entry task>
    code.push(0xe8);
    code.extend_from_slice(&(relative as i32).to_le_bytes());
    // cli; hlt; jmp -3
    code.extend_from_slice(&[0xfa, 0xf4, 0xeb, 0xfd]);
    code.extend_from_slice(image.code());

    let code_size = code.len();
    let segments = if image.globals() == 0 { 1 } else { 2 };
    let mut file = Vec::with_capacity(CODE_OFFSET as usize + code_size);
    write_header(&mut file, BASE + CODE_OFFSET, segments);
    // Executable segment: headers and code, read and execute.
    write_program_header(
        &mut file,
        PF_READ | PF_EXECUTE,
        0,
        BASE,
        (CODE_OFFSET as usize + code_size) as u64,
        (CODE_OFFSET as usize + code_size) as u64,
        0x1000,
    );
    if segments == 2 {
        // Globals: read and write, zero-filled, no file bytes.
        write_program_header(
            &mut file,
            PF_READ | PF_WRITE,
            (CODE_OFFSET as usize + code_size) as u64,
            BASE + DATA_OFFSET,
            0,
            (image.globals() * 8) as u64,
            1,
        );
    }
    file.resize(CODE_OFFSET as usize, 0);
    file.extend_from_slice(&code);
    file
}

fn write_header(file: &mut Vec<u8>, entry: u64, segments: u16) {
    file.extend_from_slice(b"\x7fELF\x02\x01\x01");
    file.resize(16, 0);
    push_u16(file, 2); // ET_EXEC
    push_u16(file, 62); // EM_X86_64
    push_u32(file, 1); // version
    push_u64(file, entry);
    push_u64(file, ELF_HEADER_SIZE as u64); // program header offset
    push_u64(file, 0); // section header offset
    push_u32(file, 0); // flags
    push_u16(file, ELF_HEADER_SIZE as u16);
    push_u16(file, PROGRAM_HEADER_SIZE as u16);
    push_u16(file, segments);
    push_u16(file, 0); // section header entry size
    push_u16(file, 0); // section header count
    push_u16(file, 0); // section name table index
}

fn write_program_header(
    file: &mut Vec<u8>,
    flags: u32,
    offset: u64,
    address: u64,
    file_size: u64,
    memory_size: u64,
    alignment: u64,
) {
    push_u32(file, PT_LOAD);
    push_u32(file, flags);
    push_u64(file, offset);
    push_u64(file, address);
    push_u64(file, address); // physical address mirrors the virtual one
    push_u64(file, file_size);
    push_u64(file, memory_size);
    push_u64(file, alignment);
}

fn push_u16(file: &mut Vec<u8>, value: u16) {
    file.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(file: &mut Vec<u8>, value: u32) {
    file.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(file: &mut Vec<u8>, value: u64) {
    file.extend_from_slice(&value.to_le_bytes());
}
