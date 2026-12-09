TOOLCHAIN ?= zig
ZIG ?= zig
CLANG ?= clang
GCC ?= riscv64-unknown-elf-gcc
NAK_PACK ?= nak-pack
LINK_SCRIPT ?= ../../nak-sdk/link.x
KEY ?= hello-c.key
NAME = hello-c
SOURCE = hello.c

CFLAGS = -std=c99 -O2 -Wall -Wextra -ffreestanding -fno-stack-protector -ffunction-sections -fdata-sections -mno-relax
LDFLAGS = -Wl,-T,$(LINK_SCRIPT) -Wl,--entry=nak_render -Wl,--gc-sections

ifeq ($(TOOLCHAIN),zig)
COMPILE = $(ZIG) cc -target riscv32-freestanding-none -mcpu=generic_rv32+m+unaligned_scalar_mem -fno-sanitize=undefined
LIBS =
else ifeq ($(TOOLCHAIN),clang)
COMPILE = $(CLANG) --target=riscv32-unknown-elf -march=rv32im -mabi=ilp32 -mno-strict-align -fuse-ld=lld -nostdlib
LIBGCC ?= $(shell $(GCC) -march=rv32im -mabi=ilp32 -print-libgcc-file-name)
LIBS = $(LIBGCC)
else ifeq ($(TOOLCHAIN),gcc)
COMPILE = $(GCC) -march=rv32im -mabi=ilp32 -mno-strict-align -nostdlib
LIBS = -lgcc
else
$(error TOOLCHAIN takes zig, clang or gcc)
endif

$(NAME).nak: $(NAME).elf $(KEY)
	$(NAK_PACK) pack $(NAME).elf --key $(KEY) --out $@

$(NAME).elf: $(SOURCE) nak.h $(LINK_SCRIPT)
	$(COMPILE) $(CFLAGS) $(LDFLAGS) $(SOURCE) $(LIBS) -o $@

$(KEY):
	$(NAK_PACK) keygen $@

clean:
	rm -f $(NAME).elf $(NAME).nak $(NAME).sym

.PHONY: clean
