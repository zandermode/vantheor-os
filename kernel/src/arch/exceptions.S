.section .text.vantheor_x86_exception_entries,"ax",@progbits

.macro exception_entry vector, has_error=0
.type vantheor_x86_exception_\vector, @function
vantheor_x86_exception_\vector:
    .if \has_error == 0
        push 0
    .endif
    push \vector
    jmp vantheor_x86_exception_common
.size vantheor_x86_exception_\vector, . - vantheor_x86_exception_\vector
.endm

exception_entry 0
exception_entry 1
exception_entry 2
exception_entry 3
exception_entry 4
exception_entry 5
exception_entry 6
exception_entry 7
exception_entry 8, 1
exception_entry 9
exception_entry 10, 1
exception_entry 11, 1
exception_entry 12, 1
exception_entry 13, 1
exception_entry 14, 1
exception_entry 15
exception_entry 16
exception_entry 17, 1
exception_entry 18
exception_entry 19
exception_entry 20
exception_entry 21, 1
exception_entry 22
exception_entry 23
exception_entry 24
exception_entry 25
exception_entry 26
exception_entry 27
exception_entry 28
exception_entry 29, 1
exception_entry 30, 1
exception_entry 31

# Local APIC timer and the remaining legacy IRQ vectors.
exception_entry 32
exception_entry 33
exception_entry 34
exception_entry 35
exception_entry 36
exception_entry 37
exception_entry 38
exception_entry 39
exception_entry 40
exception_entry 41
exception_entry 42
exception_entry 43
exception_entry 44
exception_entry 45
exception_entry 46
exception_entry 47

# Spare vectors plus the two DPL 3 software gates: Linux (0x40) and Win32 (0x41).
exception_entry 48
exception_entry 49
exception_entry 50
exception_entry 51
exception_entry 52
exception_entry 53
exception_entry 54
exception_entry 55
exception_entry 56
exception_entry 57
exception_entry 58
exception_entry 59
exception_entry 60
exception_entry 61
exception_entry 62
exception_entry 63
exception_entry 64
exception_entry 65
exception_entry 66

.type vantheor_x86_exception_common, @function
vantheor_x86_exception_common:
    cld
    push rax
    push rcx
    push rdx
    push rbx
    push rbp
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15

    # Rust uses SysV, with RDI holding TrapFrame and a 16-byte aligned call site.
    # The dispatcher returns the RSP to resume from, which may be another thread.
    mov rdi, rsp
    and rsp, -16
    call vantheor_x86_exception_dispatch
    mov rsp, rax

    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rbp
    pop rbx
    pop rdx
    pop rcx
    pop rax
    add rsp, 16
    iretq
.size vantheor_x86_exception_common, . - vantheor_x86_exception_common

.section .rodata.vantheor_x86_exception_targets,"a",@progbits
.balign 8
.global vantheor_x86_exception_targets
.type vantheor_x86_exception_targets, @object
vantheor_x86_exception_targets:
.irp vector, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66
    .quad vantheor_x86_exception_\vector
.endr
.size vantheor_x86_exception_targets, . - vantheor_x86_exception_targets
