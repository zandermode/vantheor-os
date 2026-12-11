/* Fixed-address layout for native VANTHEOR user programs.
 *
 * The kernel maps these images into its fixed user window page by page and
 * derives page permissions from segment flags, so each permission class needs
 * its own page: .text must not share a page with read-only data, or the merged
 * mapping would drop execute permission from the code. Entry is `_start`. */
ENTRY(_start)

SECTIONS
{
  . = 0x0000008000000000;
  .text : {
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
