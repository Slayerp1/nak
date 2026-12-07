#ifndef NAK_RISCV_TEST_H
#define NAK_RISCV_TEST_H

#define RVTEST_RV32U
#define RVTEST_RV64U

#define TESTNUM gp

// @INVARIANT jal.S and jalr.S overwrite ra, so RVTEST_CODE_BEGIN stores the return address of render in .bss and RVTEST_PASS and RVTEST_FAIL load it back
#define RVTEST_CODE_BEGIN \
  .pushsection .nak_manifest, "", @progbits; \
  .word 1; \
  .zero 16; \
  .word 0, 0, 16384, 65536, 0, 0; \
  .zero 640; \
  .popsection; \
  .pushsection .bss; \
  .balign 4; \
nak_return_address: \
  .zero 4; \
  .popsection; \
  .text; \
  .globl nak_render; \
nak_render: \
  sw ra, nak_return_address, t0;

#define RVTEST_CODE_END unimp

#define RVTEST_PASS \
  li a0, 0; \
  lw ra, nak_return_address; \
  ret

// @INVARIANT a fail before the first test case leaves TESTNUM at 0, so RVTEST_FAIL returns 0xFFFFFFFF for it and every fail has a nonzero a0
#define RVTEST_FAIL \
  mv a0, TESTNUM; \
  bnez a0, 1f; \
  li a0, -1; \
1: \
  lw ra, nak_return_address; \
  ret

#define RVTEST_DATA_BEGIN .balign 16;
#define RVTEST_DATA_END

#endif
