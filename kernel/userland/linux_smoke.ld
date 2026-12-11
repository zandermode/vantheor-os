/* Fixed-address layout for the Linux compatibility smoke program. */
ENTRY(_start)

SECTIONS
{
  . = 0x0000008000000000;
  .text : {
    /* lld renames sections for the large code model; keep them page local. */
    *(.text .text.* .ltext .ltext.*)
  }
  . = ALIGN(4096);
  .rodata : {
    *(.rodata .rodata.* .lrodata .lrodata.*)
    *(.data.rel.ro .data.rel.ro.*)
  }
  . = ALIGN(4096);
  .data : {
    *(.data .data.*)
    *(.got .got.*)
  }
  . = ALIGN(4096);
  .bss : {
    *(.bss .bss.*)
    *(COMMON)
  }
  /DISCARD/ : {
    *(.comment)
    *(.note .note.*)
    *(.eh_frame .eh_frame.*)
  }
}
