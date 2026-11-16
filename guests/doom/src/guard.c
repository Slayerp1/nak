#include "d_event.h"
#include "doomgeneric.h"
#include "f_wipe.h"
#include "i_timer.h"
#include "i_video.h"

typedef unsigned int nak_doom_jump_buffer[14];

int nak_doom_set_jump(nak_doom_jump_buffer buffer) __attribute__((returns_twice));
void nak_doom_long_jump(nak_doom_jump_buffer buffer) __attribute__((noreturn));

__asm__(
    ".pushsection .text.nak_doom_set_jump,\"ax\",@progbits\n"
    ".globl nak_doom_set_jump\n"
    ".type nak_doom_set_jump, @function\n"
    ".p2align 2\n"
    "nak_doom_set_jump:\n"
    "    sw ra, 0(a0)\n"
    "    sw sp, 4(a0)\n"
    "    sw s0, 8(a0)\n"
    "    sw s1, 12(a0)\n"
    "    sw s2, 16(a0)\n"
    "    sw s3, 20(a0)\n"
    "    sw s4, 24(a0)\n"
    "    sw s5, 28(a0)\n"
    "    sw s6, 32(a0)\n"
    "    sw s7, 36(a0)\n"
    "    sw s8, 40(a0)\n"
    "    sw s9, 44(a0)\n"
    "    sw s10, 48(a0)\n"
    "    sw s11, 52(a0)\n"
    "    li a0, 0\n"
    "    ret\n"
    ".size nak_doom_set_jump, . - nak_doom_set_jump\n"
    ".popsection\n"
    ".pushsection .text.nak_doom_long_jump,\"ax\",@progbits\n"
    ".globl nak_doom_long_jump\n"
    ".type nak_doom_long_jump, @function\n"
    ".p2align 2\n"
    "nak_doom_long_jump:\n"
    "    lw ra, 0(a0)\n"
    "    lw sp, 4(a0)\n"
    "    lw s0, 8(a0)\n"
    "    lw s1, 12(a0)\n"
    "    lw s2, 16(a0)\n"
    "    lw s3, 20(a0)\n"
    "    lw s4, 24(a0)\n"
    "    lw s5, 28(a0)\n"
    "    lw s6, 32(a0)\n"
    "    lw s7, 36(a0)\n"
    "    lw s8, 40(a0)\n"
    "    lw s9, 44(a0)\n"
    "    lw s10, 48(a0)\n"
    "    lw s11, 52(a0)\n"
    "    li a0, 1\n"
    "    ret\n"
    ".size nak_doom_long_jump, . - nak_doom_long_jump\n"
    ".popsection\n");

static nak_doom_jump_buffer guard_buffer;
static int is_guarding;
static char program_name[] = "doom";
static char *arguments[] = {program_name, NULL};

int nak_doom_exit_status;
int nak_doom_tic;
int nak_doom_wipe_done;
int nak_doom_mouse_x;

int nak_doom_guard(void (*call)(void))
{
    if (nak_doom_set_jump(guard_buffer) != 0)
    {
        is_guarding = 0;
        return 1;
    }
    is_guarding = 1;
    call();
    is_guarding = 0;
    return 0;
}

void exit(int status)
{
    if (!is_guarding)
    {
        __builtin_trap();
    }
    nak_doom_exit_status = status;
    // @SAFETY The jump skips C frames and at most the Rust frame of DG_SleepMs, which holds no value with a destructor
    nak_doom_long_jump(guard_buffer);
}

void nak_doom_create(void) { doomgeneric_Create(1, arguments); }
void nak_doom_read_tic(void) { nak_doom_tic = I_GetTime(); }

int nak_doom_calculate_tic_wait_ms(void)
{
    unsigned next_tic_ms = (((unsigned)I_GetTime() + 1) * 1000 + TICRATE - 1) / TICRATE;
    return (int)(next_tic_ms - (unsigned)I_GetTimeMS());
}
void nak_doom_start_wipe(void) { wipe_StartScreen(0, 0, SCREENWIDTH, SCREENHEIGHT); }
void nak_doom_end_wipe(void) { wipe_EndScreen(0, 0, SCREENWIDTH, SCREENHEIGHT); }
void nak_doom_step_wipe(void) { nak_doom_wipe_done = wipe_ScreenWipe(wipe_Melt, 0, 0, SCREENWIDTH, SCREENHEIGHT, 1); }
void nak_doom_post_mouse(void) { D_PostEvent(&(event_t){.type = ev_mouse, .data2 = nak_doom_mouse_x}); }
