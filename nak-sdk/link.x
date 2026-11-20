ENTRY(nak_render)

SECTIONS
{
  . = 0x10000;
  .text : { *(.text .text.*) . = ALIGN(4); }

  . = ALIGN(16384);
  .rodata : { *(.rodata .rodata.* .srodata .srodata.*) }

  . = ALIGN(16384) + 16384;
  . = ALIGN(65536);
  .data : { *(.data .data.* .sdata .sdata.*) }
  .bss (NOLOAD) : { *(.bss .bss.* .sbss .sbss.*) *(COMMON) }

  .nak_manifest 0 (INFO) : { KEEP(*(.nak_manifest)) }

  /DISCARD/ : { *(.eh_frame*) *(.comment) *(.riscv.attributes) }
}
