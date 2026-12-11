# Real-mode trampoline an application processor executes after a STARTUP IPI.
#
# The bootstrap processor copies this blob into a page below 1 MiB, patches the
# immediates and pointer fields named below, and marks the page executable. The
# code is position independent apart from those patches: the 64-bit stage only
# uses RIP-relative references, so it keeps working wherever the blob is copied.

.section .rodata.vantheor_smp_trampoline,"a",@progbits
.balign 16
.global vantheor_smp_trampoline
vantheor_smp_trampoline:

.code16
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x8f00
    .byte 0xbb                      # mov bx, imm16
.global vantheor_smp_trampoline_gdtr16_address
vantheor_smp_trampoline_gdtr16_address:
    .word 0
    lgdt [bx]
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    .byte 0x66, 0xea                # jmp far ptr16:32
.global vantheor_smp_trampoline_pm32_target
vantheor_smp_trampoline_pm32_target:
    .long 0
    .word 0x08

.balign 16
.code32
.global vantheor_smp_trampoline_pm32
vantheor_smp_trampoline_pm32:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov eax, cr4
    or eax, 0x20                    # CR4.PAE
    mov cr4, eax
    .byte 0xb8                      # mov eax, imm32
.global vantheor_smp_trampoline_cr3
vantheor_smp_trampoline_cr3:
    .long 0
    mov cr3, eax
    mov ecx, 0xc0000080             # IA32_EFER
    rdmsr
    or eax, 0x900                   # LME | NXE
    wrmsr
    mov eax, cr0
    or eax, 0x80000001              # PG | PE
    mov cr0, eax
    .byte 0xbb                      # mov ebx, imm32
.global vantheor_smp_trampoline_gdtr32_address
vantheor_smp_trampoline_gdtr32_address:
    .long 0
    lgdt [ebx]
    .byte 0xea                      # jmp far ptr16:32
.global vantheor_smp_trampoline_code64_target
vantheor_smp_trampoline_code64_target:
    .long 0
    .word 0x18

.balign 16
.code64
.global vantheor_smp_trampoline_code64
vantheor_smp_trampoline_code64:
    cld
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov fs, ax
    mov gs, ax
    lgdt [rip + vantheor_smp_trampoline_gdtr64]
    lidt [rip + vantheor_smp_trampoline_idtr64]
    mov ax, 0x28
    ltr ax
    # The temporary GDT and the kernel GDT agree on the flat selectors, but the
    # long-mode code selector itself must come from the kernel GDT.
    push 0x08
    lea rax, [rip + 1f]
    push rax
    retfq
1:
    mov rsp, qword ptr [rip + vantheor_smp_trampoline_stack]
    mov rdi, qword ptr [rip + vantheor_smp_trampoline_index]
    mov rax, qword ptr [rip + vantheor_smp_trampoline_entry]
    jmp rax

.balign 8
.global vantheor_smp_trampoline_gdt
vantheor_smp_trampoline_gdt:
    .quad 0
    .quad 0x00cf9a000000ffff        # 32-bit ring-0 code, flat
    .quad 0x00cf92000000ffff        # 32-bit ring-0 data, flat
    .quad 0x00af9b000000ffff        # 64-bit ring-0 code
.global vantheor_smp_trampoline_gdtr16
vantheor_smp_trampoline_gdtr16:
    .word 31
.global vantheor_smp_trampoline_gdtr16_base
vantheor_smp_trampoline_gdtr16_base:
    .long 0

.balign 8
.global vantheor_smp_trampoline_gdtr64
vantheor_smp_trampoline_gdtr64:
    .word 0
.global vantheor_smp_trampoline_gdtr64_base
vantheor_smp_trampoline_gdtr64_base:
    .quad 0

.balign 8
.global vantheor_smp_trampoline_idtr64
vantheor_smp_trampoline_idtr64:
    .word 0
.global vantheor_smp_trampoline_idtr64_base
vantheor_smp_trampoline_idtr64_base:
    .quad 0

.balign 8
.global vantheor_smp_trampoline_stack
vantheor_smp_trampoline_stack:
    .quad 0
.global vantheor_smp_trampoline_index
vantheor_smp_trampoline_index:
    .quad 0
.global vantheor_smp_trampoline_entry
vantheor_smp_trampoline_entry:
    .quad 0

.global vantheor_smp_trampoline_end
vantheor_smp_trampoline_end:
