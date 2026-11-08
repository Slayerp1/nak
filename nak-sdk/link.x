ENTRY(nak_render)

SECTIONS
{
  . = 0x1000;
  .text : { *(.text .text.*) . = ALIGN(4); }

  . = ALIGN(4096);
  .rodata : { *(.rodata .rodata.* .srodata .srodata.*) }

  . = ALIGN(4096) + 0x1000;
  .data : { *(.data .data.* .sdata .sdata.*) }
  .bss (NOLOAD) : { *(.bss .bss.* .sbss .sbss.*) *(COMMON) }
  __bss_end = .;

  .nak_manifest 0 (INFO) : { KEEP(*(.nak_manifest)) }

  /DISCARD/ : { *(.eh_frame*) *(.comment) *(.riscv.attributes) }
}
