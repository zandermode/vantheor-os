OUTPUT_FORMAT(elf64-x86-64)
OUTPUT_ARCH(i386:x86-64)
ENTRY(vantheor_kernel_entry)

PHDRS {
    text   PT_LOAD FLAGS(5);
    rodata PT_LOAD FLAGS(4);
    data   PT_LOAD FLAGS(6);
}

SECTIONS {
    . = 0x02000000;
    .text : ALIGN(4096) {
        __vantheor_text_start = .;
        KEEP(*(.text.vantheor_kernel_entry))
        *(.text .text.*)
    } :text

    .rodata : ALIGN(4096) {
        __vantheor_rodata_start = .;
        *(.rodata .rodata.* .srodata .srodata.*)
    } :rodata

    .data : ALIGN(4096) {
        __vantheor_data_start = .;
        *(.data .data.* .sdata .sdata.*)
        *(.got .got.*)
    } :data

    .bss (NOLOAD) : ALIGN(4096) {
        *(.bss .bss.* .sbss .sbss.* COMMON)
    } :data
    __vantheor_image_end = ALIGN(4096);

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr .note .note.* .comment)
    }
}
