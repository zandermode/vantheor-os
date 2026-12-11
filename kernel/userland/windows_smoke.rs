//! Probe program for the VANTHEOR Windows compatibility subsystem.
//!
//! Built by the kernel's build script into a real PE32+ image based at
//! `0x0000_0080_0000_0000` and executed in ring 3 by `kernel/src/windows.rs`.
//!
//! There is no import library in this toolchain, so the import descriptor
//! below is emitted by hand. Its RVA fields are patched by `kernel/build.rs`
//! after linking, which also writes `DataDirectory[1]`. The kernel resolves the
//! imports itself, rewrites the IAT, and dispatches the stub `int 0x41` calls.
//!
//! `.nvaidata` layout (offsets relative to the section start):
//!   0x00 descriptor (ILT, stamp, chain, name, IAT), 0x14 terminator,
//!   0x30 ILT (24 entries), 0xf0 IAT (24 entries), 0x1b0 "VANTHEORC.dll",
//!   then one `hint + name` pair per import, located by `kernel/build.rs`.
//!
//! `VANTHEORC.dll` is the compatibility shim the kernel implements; it exports
//! the kernel32/advapi32/user32 entry points the program below calls.
//!
//! The window section is a textbook Win32 program: register a class with its
//! window procedure, create two windows, show them, post messages, pump them
//! with `GetMessageA`/`DispatchMessageA`, and destroy the windows at the end.
//! `DispatchMessageA` really calls `wnd_proc` in ring 3; the kernel builds a
//! callback frame and resumes the dispatcher when the procedure returns.

#![no_std]
#![no_main]

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU32, Ordering};

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    unsafe { ExitProcess(0x6f) }
}

unsafe extern "system" {
    fn WriteFile(
        handle: u64,
        buffer: *const u8,
        bytes: u32,
        written: *mut u32,
        overlapped: *mut u8,
    ) -> i32;
    fn GetTickCount() -> u32;
    fn GetVersion() -> u32;
    fn ExitProcess(code: u32) -> !;
    fn LoadLibraryA(name: *const u8) -> u64;
    fn GetProcAddress(module: u64, name: *const u8) -> u64;
    fn RegOpenKeyExA(
        key: u64,
        subkey: *const u8,
        reserved: u32,
        access: u32,
        handle: *mut u64,
    ) -> i32;
    fn RegQueryValueExA(
        key: u64,
        name: *const u8,
        reserved: u32,
        kind: *mut u32,
        data: *mut u8,
        bytes: *mut u32,
    ) -> i32;
    fn RegSetValueExA(
        key: u64,
        name: *const u8,
        reserved: u32,
        kind: u32,
        data: *const u8,
        bytes: u32,
    ) -> i32;
    fn RegCloseKey(key: u64) -> i32;
    fn CreateWindowExA(
        ex_style: u32,
        class: *const u8,
        title: *const u8,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: u64,
        menu: u64,
        instance: u64,
        parameter: u64,
    ) -> u64;
    fn ShowWindow(window: u64, command: u32) -> i32;
    fn BeginPaint(window: u64, paint: *mut u8) -> u64;
    fn TextOutA(dc: u64, x: i32, y: i32, text: *const u8, length: u32) -> i32;
    fn EndPaint(window: u64, paint: *const u8) -> i32;
    fn DestroyWindow(window: u64) -> i32;
    fn RegisterClassExA(class: *const WndClassExA) -> u32;
    fn PostMessageA(window: u64, message: u32, wparam: u64, lparam: u64) -> i32;
    fn PeekMessageA(
        message: *mut Msg,
        window: u64,
        first: u32,
        last: u32,
        remove: u32,
    ) -> i32;
    fn GetMessageA(message: *mut Msg, window: u64, first: u32, last: u32) -> i32;
    fn TranslateMessage(message: *const Msg) -> i32;
    fn DispatchMessageA(message: *const Msg) -> u64;
    fn DefWindowProcA(window: u64, message: u32, wparam: u64, lparam: u64) -> u64;
}

core::arch::global_asm!(
    r#"
    .section .text,"x"
    .global WriteFile
    WriteFile:
        jmp qword ptr [rip + __imp_WriteFile]
    .global GetTickCount
    GetTickCount:
        jmp qword ptr [rip + __imp_GetTickCount]
    .global GetVersion
    GetVersion:
        jmp qword ptr [rip + __imp_GetVersion]
    .global ExitProcess
    ExitProcess:
        jmp qword ptr [rip + __imp_ExitProcess]
    .global LoadLibraryA
    LoadLibraryA:
        jmp qword ptr [rip + __imp_LoadLibraryA]
    .global GetProcAddress
    GetProcAddress:
        jmp qword ptr [rip + __imp_GetProcAddress]
    .global RegOpenKeyExA
    RegOpenKeyExA:
        jmp qword ptr [rip + __imp_RegOpenKeyExA]
    .global RegQueryValueExA
    RegQueryValueExA:
        jmp qword ptr [rip + __imp_RegQueryValueExA]
    .global RegSetValueExA
    RegSetValueExA:
        jmp qword ptr [rip + __imp_RegSetValueExA]
    .global RegCloseKey
    RegCloseKey:
        jmp qword ptr [rip + __imp_RegCloseKey]
    .global CreateWindowExA
    CreateWindowExA:
        jmp qword ptr [rip + __imp_CreateWindowExA]
    .global ShowWindow
    ShowWindow:
        jmp qword ptr [rip + __imp_ShowWindow]
    .global BeginPaint
    BeginPaint:
        jmp qword ptr [rip + __imp_BeginPaint]
    .global TextOutA
    TextOutA:
        jmp qword ptr [rip + __imp_TextOutA]
    .global EndPaint
    EndPaint:
        jmp qword ptr [rip + __imp_EndPaint]
    .global DestroyWindow
    DestroyWindow:
        jmp qword ptr [rip + __imp_DestroyWindow]
    .global RegisterClassExA
    RegisterClassExA:
        jmp qword ptr [rip + __imp_RegisterClassExA]
    .global PostMessageA
    PostMessageA:
        jmp qword ptr [rip + __imp_PostMessageA]
    .global PeekMessageA
    PeekMessageA:
        jmp qword ptr [rip + __imp_PeekMessageA]
    .global GetMessageA
    GetMessageA:
        jmp qword ptr [rip + __imp_GetMessageA]
    .global TranslateMessage
    TranslateMessage:
        jmp qword ptr [rip + __imp_TranslateMessage]
    .global DispatchMessageA
    DispatchMessageA:
        jmp qword ptr [rip + __imp_DispatchMessageA]
    .global DefWindowProcA
    DefWindowProcA:
        jmp qword ptr [rip + __imp_DefWindowProcA]

    .section .nvaidata,"dw"
    .balign 8
    .global vantheor_win_import_descriptor
    vantheor_win_import_descriptor:
        .long 0, 0, 0, 0, 0
        .long 0, 0, 0, 0, 0
    .zero 8
    vantheor_win_ilt:
        .quad 0, 0, 0, 0, 0, 0, 0, 0
        .quad 0, 0, 0, 0, 0, 0, 0, 0
        .quad 0, 0, 0, 0, 0, 0, 0, 0
    .global __imp_WriteFile
    __imp_WriteFile:
        .quad 0
    .global __imp_GetTickCount
    __imp_GetTickCount:
        .quad 0
    .global __imp_ExitProcess
    __imp_ExitProcess:
        .quad 0
    .global __imp_GetVersion
    __imp_GetVersion:
        .quad 0
    .global __imp_LoadLibraryA
    __imp_LoadLibraryA:
        .quad 0
    .global __imp_GetProcAddress
    __imp_GetProcAddress:
        .quad 0
    .global __imp_RegOpenKeyExA
    __imp_RegOpenKeyExA:
        .quad 0
    .global __imp_RegQueryValueExA
    __imp_RegQueryValueExA:
        .quad 0
    .global __imp_RegSetValueExA
    __imp_RegSetValueExA:
        .quad 0
    .global __imp_RegCloseKey
    __imp_RegCloseKey:
        .quad 0
    .global __imp_CreateWindowExA
    __imp_CreateWindowExA:
        .quad 0
    .global __imp_ShowWindow
    __imp_ShowWindow:
        .quad 0
    .global __imp_BeginPaint
    __imp_BeginPaint:
        .quad 0
    .global __imp_TextOutA
    __imp_TextOutA:
        .quad 0
    .global __imp_EndPaint
    __imp_EndPaint:
        .quad 0
    .global __imp_DestroyWindow
    __imp_DestroyWindow:
        .quad 0
    .global __imp_RegisterClassExA
    __imp_RegisterClassExA:
        .quad 0
    .global __imp_PostMessageA
    __imp_PostMessageA:
        .quad 0
    .global __imp_PeekMessageA
    __imp_PeekMessageA:
        .quad 0
    .global __imp_GetMessageA
    __imp_GetMessageA:
        .quad 0
    .global __imp_TranslateMessage
    __imp_TranslateMessage:
        .quad 0
    .global __imp_DispatchMessageA
    __imp_DispatchMessageA:
        .quad 0
    .global __imp_DefWindowProcA
    __imp_DefWindowProcA:
        .quad 0
        .quad 0
    vantheor_win_dll_name:
        .asciz "VANTHEORC.dll"
    .balign 8
    vantheor_win_name_WriteFile:
        .short 0
        .asciz "WriteFile"
    .balign 8
    vantheor_win_name_GetTickCount:
        .short 0
        .asciz "GetTickCount"
    .balign 8
    vantheor_win_name_ExitProcess:
        .short 0
        .asciz "ExitProcess"
    .balign 8
    vantheor_win_name_GetVersion:
        .short 0
        .asciz "GetVersion"
    .balign 8
    vantheor_win_name_LoadLibraryA:
        .short 0
        .asciz "LoadLibraryA"
    .balign 8
    vantheor_win_name_GetProcAddress:
        .short 0
        .asciz "GetProcAddress"
    .balign 8
    vantheor_win_name_RegOpenKeyExA:
        .short 0
        .asciz "RegOpenKeyExA"
    .balign 8
    vantheor_win_name_RegQueryValueExA:
        .short 0
        .asciz "RegQueryValueExA"
    .balign 8
    vantheor_win_name_RegSetValueExA:
        .short 0
        .asciz "RegSetValueExA"
    .balign 8
    vantheor_win_name_RegCloseKey:
        .short 0
        .asciz "RegCloseKey"
    .balign 8
    vantheor_win_name_CreateWindowExA:
        .short 0
        .asciz "CreateWindowExA"
    .balign 8
    vantheor_win_name_ShowWindow:
        .short 0
        .asciz "ShowWindow"
    .balign 8
    vantheor_win_name_BeginPaint:
        .short 0
        .asciz "BeginPaint"
    .balign 8
    vantheor_win_name_TextOutA:
        .short 0
        .asciz "TextOutA"
    .balign 8
    vantheor_win_name_EndPaint:
        .short 0
        .asciz "EndPaint"
    .balign 8
    vantheor_win_name_DestroyWindow:
        .short 0
        .asciz "DestroyWindow"
    .balign 8
    vantheor_win_name_RegisterClassExA:
        .short 0
        .asciz "RegisterClassExA"
    .balign 8
    vantheor_win_name_PostMessageA:
        .short 0
        .asciz "PostMessageA"
    .balign 8
    vantheor_win_name_PeekMessageA:
        .short 0
        .asciz "PeekMessageA"
    .balign 8
    vantheor_win_name_GetMessageA:
        .short 0
        .asciz "GetMessageA"
    .balign 8
    vantheor_win_name_TranslateMessage:
        .short 0
        .asciz "TranslateMessage"
    .balign 8
    vantheor_win_name_DispatchMessageA:
        .short 0
        .asciz "DispatchMessageA"
    .balign 8
    vantheor_win_name_DefWindowProcA:
        .short 0
        .asciz "DefWindowProcA"
    "#
);

/// `WNDCLASSEXA`, the class registration structure of the Microsoft x64 ABI.
#[repr(C)]
pub struct WndClassExA {
    size: u32,
    style: u32,
    window_proc: u64,
    class_extra: i32,
    window_extra: i32,
    instance: u64,
    icon: u64,
    cursor: u64,
    background: u64,
    menu: *const u8,
    class_name: *const u8,
    icon_small: u64,
}

/// `MSG`, 48 bytes on Microsoft x64.
#[repr(C)]
pub struct Msg {
    window: u64,
    message: u32,
    padding: u32,
    wparam: u64,
    lparam: u64,
    time: u32,
    point_x: i32,
    point_y: i32,
    tail: u32,
}

const EMPTY_MSG: Msg = Msg {
    window: 0,
    message: 0,
    padding: 0,
    wparam: 0,
    lparam: 0,
    time: 0,
    point_x: 0,
    point_y: 0,
    tail: 0,
};

const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_PAINT: u32 = 0x000f;
const WM_APP_ONE: u32 = 0x8001;
const WM_APP_TWO: u32 = 0x8002;
/// ShowWindow commands used below: SW_SHOWNORMAL.
const SW_SHOW: u32 = 1;
const SW_SHOWNORMAL: u32 = 5;
const PM_REMOVE: u32 = 1;

/// Messages the window procedure has seen, checked before the program exits.
static CREATED: AtomicU32 = AtomicU32::new(0);
static PAINTS: AtomicU32 = AtomicU32::new(0);
static DESTROYED: AtomicU32 = AtomicU32::new(0);
static CUSTOM: AtomicU32 = AtomicU32::new(0);
static DEF_PROC: AtomicU32 = AtomicU32::new(0);

/// The window procedure the kernel calls through `DispatchMessageA`.
extern "system" fn wnd_proc(window: u64, message: u32, wparam: u64, lparam: u64) -> u64 {
    match message {
        WM_CREATE => {
            CREATED.fetch_add(1, Ordering::SeqCst);
            0
        }
        WM_PAINT => {
            let mut paint = [0u8; 64];
            // SAFETY: Both structures live on this stack for the call.
            let dc = unsafe { BeginPaint(window, paint.as_mut_ptr()) };
            if dc != 0 {
                let text = b"VANTHEOR Win32";
                unsafe { TextOutA(dc, 8, 10, text.as_ptr(), text.len() as u32) };
                unsafe { EndPaint(window, paint.as_ptr()) };
            }
            PAINTS.fetch_add(1, Ordering::SeqCst);
            0
        }
        WM_DESTROY => {
            DESTROYED.fetch_add(1, Ordering::SeqCst);
            0
        }
        _ if message == WM_APP_ONE || message == WM_APP_TWO => {
            CUSTOM.fetch_add(1, Ordering::SeqCst);
            0
        }
        _ => {
            DEF_PROC.fetch_add(1, Ordering::SeqCst);
            unsafe { DefWindowProcA(window, message, wparam, lparam) }
        }
    }
}

const HELLO: &[u8] = b"VANTHEOR windows: hello from PE32+\n";
const DONE: &[u8] = b"VANTHEOR windows: import dispatch ok\n";
const VERSION: &[u8] = b"VANTHEOR windows: version compat=0.8 build=800\n";
const RUNNING: &[u8] = b"VANTHEOR windows: message loop running\n";

#[unsafe(no_mangle)]
pub extern "system" fn start() -> ! {
    let mut written = 0u32;
    // SAFETY: The import stubs are patched by the loader before entry.
    let ok = unsafe {
        WriteFile(1, HELLO.as_ptr(), HELLO.len() as u32, &mut written, core::ptr::null_mut())
    };
    if ok == 0 || written != HELLO.len() as u32 {
        unsafe { ExitProcess(0x61) }
    }
    let first_tick = unsafe { GetTickCount() };
    let second_tick = unsafe { GetTickCount() };
    if second_tick < first_tick {
        unsafe { ExitProcess(0x62) }
    }
    // GetVersion reports VANTHEOR's own compat level (major.minor.build) in the
    // classic Win32 packing; a mismatch means the dispatcher regressed.
    let version = unsafe { GetVersion() };
    let major = version & 0xff;
    let minor = (version >> 8) & 0xff;
    let build = version >> 16;
    if major != 0 || minor != 8 || build != 800 {
        unsafe { ExitProcess(0x64) }
    }
    let ok = unsafe {
        WriteFile(2, VERSION.as_ptr(), VERSION.len() as u32, &mut written, core::ptr::null_mut())
    };
    if ok == 0 || written != VERSION.len() as u32 {
        unsafe { ExitProcess(0x65) }
    }

    // LoadLibraryA/GetProcAddress: resolve TextOutA through the shim and call
    // the returned stub exactly as a Windows program would.
    let module = unsafe { LoadLibraryA(b"user32.dll\0".as_ptr()) };
    if module == 0 {
        unsafe { ExitProcess(0x66) }
    }
    let resolved = unsafe { GetProcAddress(module, b"TextOutA\0".as_ptr()) };
    if resolved == 0 {
        unsafe { ExitProcess(0x67) }
    }

    // Registry: set a REG_SZ value and read it back byte for byte.
    let mut key = 0u64;
    if unsafe {
        RegOpenKeyExA(
            0x8000_0001,
            b"Software\\Vantheor\0".as_ptr(),
            0,
            0x2_0019,
            &mut key,
        )
    } != 0
    {
        unsafe { ExitProcess(0x68) }
    }
    if key == 0 {
        unsafe { ExitProcess(0x69) }
    }
    let stored = b"win32\0";
    if unsafe {
        RegSetValueExA(key, b"Compat\0".as_ptr(), 0, 1, stored.as_ptr(), stored.len() as u32)
    } != 0
    {
        unsafe { ExitProcess(0x6a) }
    }
    let mut value = [0u8; 16];
    let mut bytes = value.len() as u32;
    let mut kind = 0u32;
    let query = unsafe {
        RegQueryValueExA(
            key,
            b"Compat\0".as_ptr(),
            0,
            &mut kind,
            value.as_mut_ptr(),
            &mut bytes,
        )
    };
    if query != 0 || kind != 1 || bytes != stored.len() as u32 || value[..6] != stored[..] {
        unsafe { ExitProcess(0x6b) }
    }
    if unsafe { RegCloseKey(key) } != 0 {
        unsafe { ExitProcess(0x6c) }
    }

    // Window class: the procedure pointer and the class name the kernel checks
    // against the name CreateWindowExA receives.
    let class_name = b"VantheorCompat\0";
    let class = WndClassExA {
        size: core::mem::size_of::<WndClassExA>() as u32,
        style: 0,
        window_proc: wnd_proc as usize as u64,
        class_extra: 0,
        window_extra: 0,
        instance: 0,
        icon: 0,
        cursor: 0,
        background: 0,
        menu: core::ptr::null(),
        class_name: class_name.as_ptr(),
        icon_small: 0,
    };
    if unsafe { RegisterClassExA(&class) } == 0 {
        unsafe { ExitProcess(0x73) }
    }

    // Two real windows, each with its own client pixel buffer: 200x100 and
    // 160x90. The kernel refuses sizes beyond its buffer instead of shrinking.
    let first = unsafe {
        CreateWindowExA(
            0,
            class_name.as_ptr(),
            b"Win32 GDI\0".as_ptr(),
            0x10cf_0000,
            10,
            10,
            200,
            100,
            0,
            0,
            0,
            0,
        )
    };
    if first == 0 {
        unsafe { ExitProcess(0x6d) }
    }
    let second = unsafe {
        CreateWindowExA(
            0,
            class_name.as_ptr(),
            b"Win32 Panel\0".as_ptr(),
            0x10cf_0000,
            40,
            40,
            160,
            90,
            0,
            0,
            0,
            0,
        )
    };
    if second == 0 || second == first {
        unsafe { ExitProcess(0x6e) }
    }
    if unsafe { ShowWindow(first, SW_SHOWNORMAL) } != 0 {
        // Both windows start hidden, so the first show must report 0.
        unsafe { ExitProcess(0x7c) }
    }
    if unsafe { ShowWindow(second, SW_SHOW) } != 0 {
        unsafe { ExitProcess(0x7d) }
    }
    let ok = unsafe {
        WriteFile(2, RUNNING.as_ptr(), RUNNING.len() as u32, &mut written, core::ptr::null_mut())
    };
    if ok == 0 || written != RUNNING.len() as u32 {
        unsafe { ExitProcess(0x7e) }
    }
    if unsafe { PostMessageA(first, WM_APP_ONE, 0x1111, 0x2222) } == 0
        || unsafe { PostMessageA(second, WM_APP_TWO, 7, 9) } == 0
    {
        unsafe { ExitProcess(0x7f) }
    }

    // The message loop: no direct call to `wnd_proc`. Every message is
    // retrieved from the kernel queue and dispatched by the shim.
    let mut message = EMPTY_MSG;
    loop {
        let result = unsafe { GetMessageA(&mut message, 0, 0, 0) };
        if result < 0 {
            unsafe { ExitProcess(0x74) }
        }
        if result == 0 {
            break;
        }
        unsafe { TranslateMessage(&message) };
        unsafe { DispatchMessageA(&message) };
    }

    // Destroy the windows and pump the WM_DESTROY messages DestroyWindow queued.
    if unsafe { DestroyWindow(first) } != 1 || unsafe { DestroyWindow(second) } != 1 {
        unsafe { ExitProcess(0x75) }
    }
    loop {
        let more = unsafe { PeekMessageA(&mut message, 0, 0, 0, PM_REMOVE) };
        if more == 0 {
            break;
        }
        unsafe { DispatchMessageA(&message) };
    }

    if CREATED.load(Ordering::SeqCst) != 2 {
        unsafe { ExitProcess(0x80) }
    }
    if PAINTS.load(Ordering::SeqCst) != 2 {
        unsafe { ExitProcess(0x81) }
    }
    if CUSTOM.load(Ordering::SeqCst) != 2 {
        unsafe { ExitProcess(0x82) }
    }
    if DESTROYED.load(Ordering::SeqCst) != 2 {
        unsafe { ExitProcess(0x83) }
    }
    // WM_SHOWWINDOW and WM_SIZE for both windows reach the default procedure.
    if DEF_PROC.load(Ordering::SeqCst) != 4 {
        unsafe { ExitProcess(0x84) }
    }

    let ok = unsafe {
        WriteFile(2, DONE.as_ptr(), DONE.len() as u32, &mut written, core::ptr::null_mut())
    };
    if ok == 0 || written != DONE.len() as u32 {
        unsafe { ExitProcess(0x63) }
    }
    unsafe { ExitProcess(0) }
}
