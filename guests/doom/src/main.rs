#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int, c_uchar, c_uint};
use core::mem;
use core::slice;

use nak_sdk::{
    EVENT_KEY_DOWN, FRAME_INPUT_HAS_CAPTURE, Frame, HID_KEY_A, HID_KEY_ARROW_DOWN,
    HID_KEY_ARROW_LEFT, HID_KEY_ARROW_RIGHT, HID_KEY_ARROW_UP, HID_KEY_BACKSPACE, HID_KEY_D,
    HID_KEY_E, HID_KEY_ENTER, HID_KEY_ESCAPE, HID_KEY_Q, HID_KEY_R, HID_KEY_S, HID_KEY_SHIFT_LEFT,
    HID_KEY_SHIFT_RIGHT, HID_KEY_SPACE, HID_KEY_TAB, HID_KEY_W, HID_KEY_Y, MB,
    POINTER_BUTTON_PRIMARY, POINTER_BUTTON_SECONDARY, SUBPX_PER_UNIT, Style, Tone, Ui, Variant,
    WHEEL_UNIT_PIXEL, id, nak_main,
};

mod libc;

const SCREEN_WIDTH: u16 = 320;
const SCREEN_HEIGHT: u16 = 200;
const SCREEN_PIXELS: usize = SCREEN_WIDTH as usize * SCREEN_HEIGHT as usize;
const PALETTE_COLORS: usize = 256;
const OPAQUE_ALPHA: u8 = 0xFF;
const MIN_PICTURE_WIDTH: u32 = 8;
const HUD_GAP: u16 = 8;
const FULL_HUD_MIN_WIDTH: u32 = 920;
const FULL_HUD: HudForm = HudForm {
    height: 48,
    padding_x: 16,
    gap: 12,
    font_size: 20,
    counter_font_size: 24,
    badge_height: 32,
    badge_padding_x: 10,
    shows_title: true,
    count_labels: ["Kills ", "Items ", "Secrets "],
    count_separator: " / ",
    play_hint: "Click or press Enter to play, hold Esc to leave",
};
const COMPACT_HUD: HudForm = HudForm {
    height: 36,
    padding_x: 10,
    gap: 8,
    font_size: 14,
    counter_font_size: 16,
    badge_height: 24,
    badge_padding_x: 8,
    shows_title: false,
    count_labels: ["K ", "I ", "S "],
    count_separator: "/",
    play_hint: "Click to play",
};
const OUTSIDE_LEVEL_TITLE: &str = "DOOM";
const QUIT_TEXT: &str = "You quit DOOM. Press Reload to play again.";
const ERROR_TITLE: &str = "DOOM stopped";
const CLOCK_WAIT_MESSAGE: &str = "DOOM waited for its clock inside one frame";
const TIMEDEMO_BUTTON: u64 = id("timedemo");
const TIMEDEMO_LABEL: &str = "Timedemo";
const STOP_LABEL: &str = "Stop";
const FIRST_DEMO: &CStr = c"demo1";
const MIN_BENCH_TICS: c_int = TICS_PER_SECOND;
const CARD_PADDING: u16 = 24;
const CARD_GAP: u16 = 12;
const CARD_TITLE_FONT_SIZE: u16 = 24;
const CARD_FONT_SIZE: u16 = 20;
const CARD_MESSAGE_FONT_SIZE: u16 = 16;
const RATE_WINDOW_US: u64 = 500_000;
const MICROSECONDS_PER_SECOND: u64 = 1_000_000;
const KEY_RING_CAPACITY: usize = 64;
const CLOCK_BASE_MS: u32 = 1_000;
const TICS_PER_SECOND: c_int = 35;
const GS_LEVEL: c_int = 0;
const MOUSE_TURN_NUMERATOR: c_int = 5;
// Mouse motion arrives in 1/16-count units, so scaling by `SUBPX_PER_UNIT` preserves the 5/4 turn ratio per count
const MOUSE_TURN_DENOMINATOR: c_int = 4 * SUBPX_PER_UNIT;
const WHEEL_SUBPX_PER_NOTCH_PX: i32 = 48 * SUBPX_PER_UNIT;
const MAX_MOUSE_TURN_PER_TIC: c_int = 2048;
const KEY_RIGHTARROW: u8 = 0xAE; // Right arrow
const KEY_LEFTARROW: u8 = 0xAC; // Left arrow
const KEY_UPARROW: u8 = 0xAD; // W and Up arrow
const KEY_DOWNARROW: u8 = 0xAF; // S and Down arrow
const KEY_STRAFE_L: u8 = 0xA0; // A
const KEY_STRAFE_R: u8 = 0xA1; // D
const KEY_USE: u8 = 0xA2; // E
const KEY_FIRE: u8 = 0xA3; // Space
const KEY_ESCAPE: u8 = 27; // Esc
const KEY_ENTER: u8 = 13; // Enter
const KEY_TAB: u8 = 9; // Tab
const KEY_BACKSPACE: u8 = 0x7F; // Backspace
const KEY_RSHIFT: u8 = 0x80 + 0x36; // Shift
const KEY_PREVIOUS_WEAPON: u8 = b'['; // Q
const KEY_NEXT_WEAPON: u8 = b']'; // R
const BUTTON_FORWARD: u32 = 1 << 0;
const BUTTON_BACKWARD: u32 = 1 << 1;
const BUTTON_STRAFE_LEFT: u32 = 1 << 2;
const BUTTON_STRAFE_RIGHT: u32 = 1 << 3;
const BUTTON_TURN_LEFT: u32 = 1 << 4;
const BUTTON_TURN_RIGHT: u32 = 1 << 5;
const BUTTON_FIRE: u32 = 1 << 6;
const BUTTON_USE: u32 = 1 << 7;
const BUTTON_RUN: u32 = 1 << 8;
const BUTTON_PREVIOUS_WEAPON: u32 = 1 << 9;
const BUTTON_NEXT_WEAPON: u32 = 1 << 10;
const BUTTON_ENTER: u32 = 1 << 11;
const BUTTON_MENU: u32 = 1 << 12;
const BUTTON_MAP: u32 = 1 << 13;
const BUTTON_YES: u32 = 1 << 14;
const BUTTON_MENU_BACK: u32 = 1 << 15;
#[rustfmt::skip]
const BUTTON_KEYS: [ButtonKey; 16] = [
    ButtonKey::new(BUTTON_FORWARD,         KEY_UPARROW),
    ButtonKey::new(BUTTON_BACKWARD,        KEY_DOWNARROW),
    ButtonKey::new(BUTTON_STRAFE_LEFT,     KEY_STRAFE_L),
    ButtonKey::new(BUTTON_STRAFE_RIGHT,    KEY_STRAFE_R),
    ButtonKey::new(BUTTON_TURN_LEFT,       KEY_LEFTARROW),
    ButtonKey::new(BUTTON_TURN_RIGHT,      KEY_RIGHTARROW),
    ButtonKey::new(BUTTON_FIRE,            KEY_FIRE),
    ButtonKey::new(BUTTON_USE,             KEY_USE),
    ButtonKey::new(BUTTON_RUN,             KEY_RSHIFT),
    ButtonKey::new(BUTTON_PREVIOUS_WEAPON, KEY_PREVIOUS_WEAPON),
    ButtonKey::new(BUTTON_NEXT_WEAPON,     KEY_NEXT_WEAPON),
    ButtonKey::new(BUTTON_ENTER,           KEY_ENTER),
    ButtonKey::new(BUTTON_MENU,            KEY_ESCAPE),
    ButtonKey::new(BUTTON_MAP,             KEY_TAB),
    ButtonKey::new(BUTTON_YES,             b'y'),
    ButtonKey::new(BUTTON_MENU_BACK,       KEY_BACKSPACE),
];
// The scancode names the place of the key, so W A S D stay on the same keys under a Greek or an AZERTY layout
#[rustfmt::skip]
const HELD_KEYS: [HeldKey; 19] = [
    HeldKey::new(HID_KEY_W,           BUTTON_FORWARD),
    HeldKey::new(HID_KEY_ARROW_UP,    BUTTON_FORWARD),
    HeldKey::new(HID_KEY_S,           BUTTON_BACKWARD),
    HeldKey::new(HID_KEY_ARROW_DOWN,  BUTTON_BACKWARD),
    HeldKey::new(HID_KEY_A,           BUTTON_STRAFE_LEFT),
    HeldKey::new(HID_KEY_D,           BUTTON_STRAFE_RIGHT),
    HeldKey::new(HID_KEY_ARROW_LEFT,  BUTTON_TURN_LEFT),
    HeldKey::new(HID_KEY_ARROW_RIGHT, BUTTON_TURN_RIGHT),
    HeldKey::new(HID_KEY_SPACE,       BUTTON_FIRE),
    HeldKey::new(HID_KEY_E,           BUTTON_USE),
    HeldKey::new(HID_KEY_SHIFT_LEFT,  BUTTON_RUN),
    HeldKey::new(HID_KEY_SHIFT_RIGHT, BUTTON_RUN),
    HeldKey::new(HID_KEY_Q,           BUTTON_PREVIOUS_WEAPON),
    HeldKey::new(HID_KEY_R,           BUTTON_NEXT_WEAPON),
    HeldKey::new(HID_KEY_ENTER,       BUTTON_ENTER),
    HeldKey::new(HID_KEY_ESCAPE,      BUTTON_MENU),
    HeldKey::new(HID_KEY_TAB,         BUTTON_MAP),
    HeldKey::new(HID_KEY_Y,           BUTTON_YES),
    HeldKey::new(HID_KEY_BACKSPACE,   BUTTON_MENU_BACK),
];
const SAVE_NAMING_BUTTONS: u32 = BUTTON_ENTER | BUTTON_MENU | BUTTON_MENU_BACK;
const EMPTY_KEY_RING: KeyRing = KeyRing {
    events: [KeyEvent {
        key: 0,
        is_pressed: false,
    }; KEY_RING_CAPACITY],
    first: 0,
    len: 0,
};

static GAME: Global<Game> = Global::new(Game {
    stop: None,
    is_wiping: false,
    owes_pause: false,
    owes_display: false,
    last_tic: 0,
    has_capture: false,
    buttons: 0,
    mouse_buttons: 0,
    motion_x: 0,
    wheel: Wheel {
        subpx: 0,
        pending_notches: 0,
        is_lit: false,
    },
    timedemo: None,
    bench_fps: None,
    pending_keyups: EMPTY_KEY_RING,
    due_keyups: EMPTY_KEY_RING,
    draw_rate: DrawRate {
        started_us: None,
        drawn_at_start: 0,
        draws_per_second: 0,
    },
});
static CLOCK: Global<Clock> = Global::new(Clock {
    now_ms: 0,
    slept_ms: 0,
    is_initializing: true,
});
static KEYS: Global<KeyRing> = Global::new(EMPTY_KEY_RING);
static SCREEN: Global<Screen> = Global::new(Screen {
    pixels: [[0; 4]; SCREEN_PIXELS],
    palette: [[0; 4]; PALETTE_COLORS],
    holds_picture: false,
    drawn_frames: 0,
});

unsafe extern "C" {
    fn nak_doom_guard(call: unsafe extern "C" fn()) -> c_int;
    fn nak_doom_create();
    fn nak_doom_read_tic();
    fn nak_doom_calculate_tic_wait_ms() -> c_int;
    fn nak_doom_start_wipe();
    fn nak_doom_end_wipe();
    fn nak_doom_step_wipe();
    fn nak_doom_post_mouse();
    fn I_StartFrame();
    fn TryRunTics();
    fn D_Display();
    fn M_StartControlPanel();
    fn M_Drawer();
    fn I_FinishUpdate();
    fn G_DeferedPlayDemo(name: *mut c_char);
    fn exit(status: c_int) -> !;
    fn nak_doom_read_hud() -> DoomHud;
    static mut nak_doom_exit_status: c_int;
    static mut nak_doom_tic: c_int;
    static mut nak_doom_wipe_done: c_int;
    static mut nak_doom_mouse_x: c_int;
    static mut DG_ScreenBuffer: *const u8;
    static mut colors: [u32; PALETTE_COLORS];
    static mut palette_changed: c_uint;
    static mut gamestate: c_int;
    static mut wipegamestate: c_int;
    static mut demoplayback: c_uint;
    static mut advancedemo: c_uint;
    static mut usergame: c_uint;
    static mut singletics: c_uint;
    static mut gametic: c_int;
    static mut menuactive: c_uint;
    static mut precache: c_uint;
    static mut key_prevweapon: c_int;
    static mut key_nextweapon: c_int;
    static mut saveStringEnter: c_int;
}

#[unsafe(no_mangle)]
pub extern "C" fn DG_Init() {}

#[unsafe(no_mangle)]
pub extern "C" fn DG_SetWindowTitle(_title: *const c_char) {}

#[unsafe(no_mangle)]
pub extern "C" fn DG_GetTicksMs() -> u32 {
    let clock = unsafe { &*CLOCK.as_ptr() };
    clock
        .now_ms
        .wrapping_add(clock.slept_ms)
        .wrapping_add(CLOCK_BASE_MS)
}

#[unsafe(no_mangle)]
pub extern "C" fn DG_SleepMs(ms: u32) {
    let clock = unsafe { &mut *CLOCK.as_ptr() };
    if !clock.is_initializing {
        libc::set_stop_message(CLOCK_WAIT_MESSAGE);
        unsafe { exit(1) }
    }
    clock.slept_ms += ms;
}

/// # Safety
/// `pressed` and `key` point at writable memory, as `I_GetEvent` passes them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn DG_GetKey(pressed: *mut c_int, key: *mut c_uchar) -> c_int {
    let keys = unsafe { &mut *KEYS.as_ptr() };
    let Some(event) = keys.pop() else {
        return 0;
    };
    unsafe {
        *pressed = c_int::from(event.is_pressed);
        *key = event.key;
    }
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn DG_DrawFrame() {
    let screen = unsafe { &mut *SCREEN.as_ptr() };
    if screen.holds_picture {
        return;
    }
    screen.drawn_frames = screen.drawn_frames.wrapping_add(1);
    unsafe {
        if palette_changed != 0 {
            palette_changed = 0;
            let palette = (&raw const colors).read();
            for (color, rgb) in screen.palette.iter_mut().zip(palette) {
                let [_, red, green, blue] = rgb.to_be_bytes();
                *color = [red, green, blue, OPAQUE_ALPHA];
            }
        }
        let indices = slice::from_raw_parts(DG_ScreenBuffer, SCREEN_PIXELS);
        for (pixel, &index) in screen.pixels.iter_mut().zip(indices) {
            *pixel = screen.palette[usize::from(index)];
        }
    }
}

fn render(frame: &Frame, ui: &mut Ui) {
    // @SAFETY no DG_ callback touches GAME, so its reference may live across the calls into the C code
    let game = unsafe { &mut *GAME.as_ptr() };
    if game.stop.is_none() {
        unsafe { (*CLOCK.as_ptr()).now_ms = (frame.timestamp_us() / 1000) as u32 };
        if frame.clicked_id() == TIMEDEMO_BUTTON {
            unsafe { switch_timedemo(game, frame.timestamp_us()) };
        }
        if unsafe { advance_game(game, frame) }.is_none() {
            game.stop = Some(if unsafe { nak_doom_exit_status } == 0 {
                Stop::Quit
            } else {
                Stop::Error
            });
        }
    }
    let drawn_frames = unsafe { (*SCREEN.as_ptr()).drawn_frames };
    game.draw_rate
        .record_frames(frame.timestamp_us(), drawn_frames);
    write_page(frame, ui, game);
    if game.stop.is_none() {
        if game.timedemo.is_some() || game.owes_display || game.wheel.is_pending() {
            ui.request_redraw();
        } else {
            // The floor keeps the pane waking once the u32 clock of I_GetTime wraps after 34 hours of play
            let wait_ms = unsafe { nak_doom_calculate_tic_wait_ms() }.max(1) as u64;
            ui.request_redraw_at(frame.timestamp_us() + wait_ms * 1000);
        }
        if !ui.is_hovered(TIMEDEMO_BUTTON) {
            ui.request_capture();
        }
    }
}

fn run_doom(call: unsafe extern "C" fn()) -> Option<()> {
    (unsafe { nak_doom_guard(call) } == 0).then_some(())
}

unsafe fn advance_game(game: &mut Game, frame: &Frame) -> Option<()> {
    unsafe {
        let is_naming_save = saveStringEnter != 0;
        let has_capture = frame.input_flags() & FRAME_INPUT_HAS_CAPTURE != 0;
        let motion_x = read_input(game, frame, is_naming_save, has_capture);
        let held = calculate_held_buttons(game, frame, has_capture);
        // @INVARIANT While a save is named the buttons keep only Enter, Esc and Backspace, and the restricted value is the one kept, so a W held at the start sends its keyup and the end sends no keyup without its keydown
        let buttons = if is_naming_save {
            held & SAVE_NAMING_BUTTONS
        } else {
            held
        };
        queue_button_changes(game.buttons, buttons);
        game.buttons = buttons;
        game.wheel.finish_render();
        if game.has_capture != has_capture {
            game.owes_pause = game.has_capture;
        }
        game.has_capture = has_capture;
        game.motion_x = if has_capture {
            game.motion_x
                .saturating_add(motion_x.saturating_mul(MOUSE_TURN_NUMERATOR))
        } else {
            0
        };
        if (*CLOCK.as_ptr()).is_initializing {
            key_prevweapon = c_int::from(KEY_PREVIOUS_WEAPON);
            key_nextweapon = c_int::from(KEY_NEXT_WEAPON);
            run_doom(nak_doom_create)?;
            (*CLOCK.as_ptr()).is_initializing = false;
            libc::take_file_opened();
            run_doom(nak_doom_read_tic)?;
            game.last_tic = nak_doom_tic;
            return Some(());
        }
        if game.owes_display {
            game.owes_display = false;
            return draw_tic(game);
        }
        run_doom(nak_doom_read_tic)?;
        if nak_doom_tic == game.last_tic && game.timedemo.is_none() {
            return Some(());
        }
        game.last_tic = nak_doom_tic;
        let motion_x = mem::take(&mut game.motion_x);
        if game.is_wiping {
            run_doom(nak_doom_step_wipe)?;
            game.is_wiping = nak_doom_wipe_done == 0;
            run_doom(M_Drawer)?;
            return run_doom(I_FinishUpdate);
        }
        run_doom(I_StartFrame)?;
        // @INVARIANT G_Responder assigns the mouse motion, so the motion of every call since the last tic reaches DOOM as one event, and angleturn is a short that the limit keeps from wrapping
        if gamestate == GS_LEVEL && menuactive == 0 {
            let turn = motion_x / MOUSE_TURN_DENOMINATOR;
            game.motion_x = motion_x % MOUSE_TURN_DENOMINATOR;
            if turn != 0 {
                nak_doom_mouse_x = turn.clamp(-MAX_MOUSE_TURN_PER_TIC, MAX_MOUSE_TURN_PER_TIC);
                run_doom(nak_doom_post_mouse)?;
            }
        }
        // @INVARIANT A typed key goes down in one tic and up in the next, so G_BuildTiccmd finds it in gamekeydown
        let keys = &mut *KEYS.as_ptr();
        while let Some(keyup) = game.due_keyups.pop() {
            keys.push(keyup);
        }
        mem::swap(&mut game.due_keyups, &mut game.pending_keyups);
        run_doom(TryRunTics)?;
        // A demo that ran to its end sets advancedemo, and the next RunTic would clear the deferred demo and show the next page, so a running Timedemo takes the advance back and replays the first demo until Stop
        if demoplayback == 0 && advancedemo != 0 && game.timedemo.is_some() {
            advancedemo = 0;
            G_DeferedPlayDemo(FIRST_DEMO.as_ptr().cast_mut());
        } else if demoplayback == 0 {
            end_timedemo(game, frame.timestamp_us());
        }
        // A tic that opened a file saved, loaded or listed the saved games, and its drawing waits for the next render so the two costs never share one fuel budget
        if libc::take_file_opened() {
            precache = 1;
            game.owes_display = true;
            return Some(());
        }
        draw_tic(game)
    }
}

unsafe fn draw_tic(game: &mut Game) -> Option<()> {
    unsafe {
        if gamestate == wipegamestate {
            // The pause waits for an empty ring, because an Esc still waiting there would close the menu it opens
            if game.owes_pause && (*KEYS.as_ptr()).is_empty() {
                game.owes_pause = false;
                if gamestate == GS_LEVEL && demoplayback == 0 {
                    run_doom(M_StartControlPanel)?;
                }
            }
            return run_doom(D_Display);
        }
        // With wipegamestate already equal to gamestate D_Display draws the new scene without a wipe, and the held picture keeps the old scene on screen until the melt starts in the next tic
        run_doom(nak_doom_start_wipe)?;
        wipegamestate = gamestate;
        (*SCREEN.as_ptr()).holds_picture = true;
        run_doom(D_Display)?;
        (*SCREEN.as_ptr()).holds_picture = false;
        run_doom(nak_doom_end_wipe)?;
        game.is_wiping = true;
        Some(())
    }
}

// singletics makes TryRunTics build and run one tic in every call whatever the clock reads, and after the run NetUpdate builds at most three tics for the time the run took, so the run never moves the clock of DOOM
unsafe fn switch_timedemo(game: &mut Game, now_us: u64) {
    if game.timedemo.is_some() {
        unsafe { end_timedemo(game, now_us) };
        return;
    }
    unsafe {
        singletics = 1;
        G_DeferedPlayDemo(FIRST_DEMO.as_ptr().cast_mut());
        game.timedemo = Some(TimedemoRun {
            started_us: now_us,
            first_tic: gametic,
        });
    }
    game.bench_fps = None;
}

unsafe fn end_timedemo(game: &mut Game, now_us: u64) {
    let Some(run) = game.timedemo.take() else {
        return;
    };
    unsafe { singletics = 0 };
    let tics = unsafe { gametic }.saturating_sub(run.first_tic);
    let elapsed_us = now_us.saturating_sub(run.started_us);
    if tics >= MIN_BENCH_TICS && elapsed_us > 0 {
        let fps = tics as u64 * MICROSECONDS_PER_SECOND / elapsed_us;
        game.bench_fps = Some(fps as u32);
    }
}

// Reads the events of the frame into the mouse buttons and the wheel of the game. A save being named takes the typed text, and
// outside the naming every ASCII key goes to DOOM as a key of its layout (weapons, map, cheats), with y left to the Y button.
// Returns the motion of the mouse in sixteenths of a count.
fn read_input(game: &mut Game, frame: &Frame, is_naming_save: bool, has_capture: bool) -> c_int {
    let mut motion_x: c_int = 0;
    for event in frame.events() {
        if let Some(pointer) = event.pointer() {
            game.mouse_buttons = pointer.buttons;
            motion_x = motion_x.saturating_add(pointer.delta_x);
        } else if let Some(wheel) = event.wheel()
            && has_capture
        {
            let notch_subpx = if wheel.unit == WHEEL_UNIT_PIXEL {
                WHEEL_SUBPX_PER_NOTCH_PX
            } else {
                SUBPX_PER_UNIT
            };
            game.wheel.add(wheel.dy_subpx, notch_subpx);
        } else if let Some(text) = event.text_committed()
            && has_capture
            && is_naming_save
        {
            let typed = frame.read_input_text(text.text_offset, text.text_len);
            unsafe { queue_typed_keys(game, typed) };
        } else if let Some(key) = event.key()
            && has_capture
            && !is_naming_save
            && event.kind == EVENT_KEY_DOWN
            && key.repeat == 0
            && let Some(character) = char::from_u32(key.logical_key)
            && character.is_ascii()
            && !character.is_ascii_control()
            && !matches!(character, 'y' | 'Y')
        {
            let mut typed = [0; 4];
            unsafe { queue_typed_keys(game, character.encode_utf8(&mut typed)) };
        }
    }
    motion_x
}

fn calculate_held_buttons(game: &Game, frame: &Frame, has_capture: bool) -> u32 {
    if !has_capture {
        return 0;
    }
    let keys = HELD_KEYS
        .iter()
        .filter(|held| frame.is_scancode_down(held.scancode))
        .fold(0, |buttons, held| buttons | held.button);
    let fire = if game.mouse_buttons & POINTER_BUTTON_PRIMARY != 0 {
        BUTTON_FIRE
    } else {
        0
    };
    let use_button = if game.mouse_buttons & POINTER_BUTTON_SECONDARY != 0 {
        BUTTON_USE
    } else {
        0
    };
    keys | fire | use_button | game.wheel.calculate_button()
}

// DOOM keeps only ASCII
unsafe fn queue_typed_keys(game: &mut Game, typed: &str) {
    let keys = unsafe { &mut *KEYS.as_ptr() };
    let typed = typed.bytes().filter(u8::is_ascii);
    for key in typed.map(|byte| byte.to_ascii_lowercase()) {
        keys.push(KeyEvent {
            key,
            is_pressed: true,
        });
        game.pending_keyups.push(KeyEvent {
            key,
            is_pressed: false,
        });
    }
}

unsafe fn queue_button_changes(previous: u32, current: u32) {
    let keys = unsafe { &mut *KEYS.as_ptr() };
    let changed = previous ^ current;
    for button_key in &BUTTON_KEYS {
        if changed & button_key.button != 0 {
            keys.push(KeyEvent {
                key: button_key.key,
                is_pressed: current & button_key.button != 0,
            });
        }
    }
}

fn write_page(frame: &Frame, ui: &mut Ui, game: &Game) {
    let viewport = [ui.viewport_w().every_px(), ui.viewport_h().every_px()];
    let hud = if calculate_picture_width(viewport, &FULL_HUD) >= FULL_HUD_MIN_WIDTH {
        &FULL_HUD
    } else {
        &COMPACT_HUD
    };
    let picture_w = calculate_picture_width(viewport, hud);
    let picture_h = picture_w * u32::from(SCREEN_HEIGHT) / u32::from(SCREEN_WIDTH);
    let [picture_w, picture_h] = [picture_w, picture_h].map(|size| size as u16);
    let page = Style::new()
        .col()
        .expand_w()
        .expand_h()
        .center_main()
        .center_cross()
        .gap(HUD_GAP)
        .bg(ui.theme.bg);
    ui.container(page, |ui| {
        match game.stop {
            None => {
                let picture = Style::new()
                    .w(picture_w)
                    .h(picture_h)
                    .fit_fill()
                    .pixelated();
                let pixels = unsafe { &(*SCREEN.as_ptr()).pixels };
                ui.pixels(picture, pixels, SCREEN_WIDTH, SCREEN_HEIGHT);
            }
            Some(stop) => write_stop_card(ui, stop, picture_w, picture_h),
        }
        write_hud(frame, ui, hud, picture_w, game);
    });
}

fn calculate_picture_width([viewport_w, viewport_h]: [u16; 2], hud: &HudForm) -> u32 {
    let picture_h = u32::from(viewport_h.saturating_sub(hud.height + HUD_GAP));
    u32::from(viewport_w)
        .min(picture_h * u32::from(SCREEN_WIDTH) / u32::from(SCREEN_HEIGHT))
        .max(MIN_PICTURE_WIDTH)
}

fn write_stop_card(ui: &mut Ui, stop: Stop, width: u16, height: u16) {
    let theme = ui.theme;
    let card = ui
        .style_panel()
        .col()
        .center_main()
        .center_cross()
        .w(width)
        .h(height)
        .pad(CARD_PADDING)
        .gap(CARD_GAP);
    ui.container(card, |ui| {
        let line = Style::new().expand_w().wrap().font_size(CARD_FONT_SIZE);
        match stop {
            Stop::Quit => {
                ui.text(line, QUIT_TEXT);
            }
            Stop::Error => {
                ui.text(line.font_size(CARD_TITLE_FONT_SIZE), ERROR_TITLE);
                let message = line
                    .font_size(CARD_MESSAGE_FONT_SIZE)
                    .text_color(theme.text_muted);
                ui.text(message, libc::get_stop_message());
            }
        }
    });
}

fn write_hud(frame: &Frame, ui: &mut Ui, hud: &HudForm, width: u16, game: &Game) {
    let theme = ui.theme;
    let bar = ui
        .style_panel()
        .row()
        .center_cross()
        .w(width)
        .h(hud.height)
        .pad_xy(hud.padding_x, 0)
        .gap(hud.gap);
    ui.container(bar, |ui| {
        let text = Style::new().font_size(hud.font_size);
        let spacer = Style::new().expand_w();
        if game.stop.is_some() {
            ui.text(text, OUTSIDE_LEVEL_TITLE);
            return;
        }
        let stats = (unsafe { gamestate } == GS_LEVEL).then(|| unsafe { nak_doom_read_hud() });
        let level_title = stats.as_ref().map_or("", read_level_title);
        if stats.is_some() {
            ui.title(level_title);
        }
        let is_player_game = unsafe { usergame } != 0;
        if is_player_game && let Some(stats) = &stats {
            write_level_stats(ui, hud, text, spacer, stats, level_title);
        } else {
            if hud.shows_title {
                ui.text(text, OUTSIDE_LEVEL_TITLE);
            }
            ui.element(spacer);
            if frame.input_flags() & FRAME_INPUT_HAS_CAPTURE == 0 {
                ui.text(text.text_color(theme.text_muted), hud.play_hint);
            }
        }
        ui.element(spacer);
        if !is_player_game {
            write_timedemo_controls(ui, hud, game);
        }
        let counter = Style::new()
            .font_size(hud.counter_font_size)
            .text_color(theme.primary);
        let draws_per_second = game.draw_rate.draws_per_second;
        ui.text(counter, ("DOOM ", draws_per_second, " fps"));
    });
}

fn write_level_stats(
    ui: &mut Ui,
    hud: &HudForm,
    text: Style,
    spacer: Style,
    stats: &DoomHud,
    level_title: &str,
) {
    if hud.shows_title {
        ui.text(text, level_title);
    }
    ui.element(spacer);
    let counts = [
        [stats.kills, stats.total_kills],
        [stats.items, stats.total_items],
        [stats.secrets, stats.total_secrets],
    ];
    for (label, [count, total]) in hud.count_labels.into_iter().zip(counts) {
        write_count_badge(ui, hud, label, count, total);
    }
    let seconds = stats.level_tics / TICS_PER_SECOND;
    ui.text(text, format_args!("{}:{:02}", seconds / 60, seconds % 60));
}

fn read_level_title(stats: &DoomHud) -> &'static str {
    unsafe { CStr::from_ptr(stats.title) }
        .to_str()
        .unwrap_or_default()
}

fn write_count_badge(ui: &mut Ui, hud: &HudForm, label: &str, count: c_int, total: c_int) {
    let tone = if total > 0 && count >= total {
        Tone::Success
    } else {
        Tone::Neutral
    };
    let badge = style_hud_badge(ui, hud, tone);
    let [count, total] = [count, total].map(|value| value.max(0) as u32);
    ui.text(badge, (label, count, hud.count_separator, total));
}

fn write_timedemo_controls(ui: &mut Ui, hud: &HudForm, game: &Game) {
    if let Some(fps) = game.bench_fps {
        let badge = style_hud_badge(ui, hud, Tone::Neutral);
        ui.text(badge, ("Bench ", fps, " fps"));
    }
    let button = ui
        .style_button(TIMEDEMO_BUTTON, Variant::Secondary)
        .h(hud.badge_height)
        .pad_xy(hud.badge_padding_x, 0)
        .font_size(hud.font_size);
    let label = if game.timedemo.is_some() {
        STOP_LABEL
    } else {
        TIMEDEMO_LABEL
    };
    ui.text(button, label);
}

fn style_hud_badge(ui: &Ui, hud: &HudForm, tone: Tone) -> Style {
    ui.style_badge(tone)
        .h(hud.badge_height)
        .pad_xy(hud.badge_padding_x, 0)
        .radius(hud.badge_height / 2)
        .font_size(hud.font_size)
}

struct Global<T>(UnsafeCell<T>);

// @SAFETY The guest runs on one thread. A reference from as_ptr lives either between two calls into the C code or inside one DG_ callback, so no two of them overlap
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    const fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

#[rustfmt::skip]
struct Game {
    stop           : Option<Stop>,
    is_wiping      : bool,
    owes_pause     : bool,
    owes_display   : bool,
    last_tic       : c_int,
    has_capture    : bool,
    buttons        : u32,
    mouse_buttons  : u8,
    motion_x       : c_int,
    wheel          : Wheel,
    timedemo       : Option<TimedemoRun>,
    bench_fps      : Option<u32>,
    pending_keyups : KeyRing,
    due_keyups     : KeyRing,
    draw_rate      : DrawRate,
}

struct TimedemoRun {
    started_us: u64,
    first_tic: c_int,
}

#[rustfmt::skip]
struct HudForm {
    height            : u16,
    padding_x         : u16,
    gap               : u16,
    font_size         : u16,
    counter_font_size : u16,
    badge_height      : u16,
    badge_padding_x   : u16,
    shows_title       : bool,
    count_labels      : [&'static str; 3],
    count_separator   : &'static str,
    play_hint         : &'static str,
}

#[derive(Copy, Clone)]
enum Stop {
    Quit,
    Error,
}

struct DrawRate {
    started_us: Option<u64>,
    drawn_at_start: u32,
    draws_per_second: u32,
}

impl DrawRate {
    fn record_frames(&mut self, now_us: u64, drawn_frames: u32) {
        if let Some(started_us) = self.started_us {
            let elapsed_us = now_us.saturating_sub(started_us);
            if elapsed_us < RATE_WINDOW_US {
                return;
            }
            let drawn = u64::from(drawn_frames.wrapping_sub(self.drawn_at_start));
            self.draws_per_second = (drawn * MICROSECONDS_PER_SECOND / elapsed_us) as u32;
        }
        self.started_us = Some(now_us);
        self.drawn_at_start = drawn_frames;
    }
}

struct Clock {
    now_ms: u32,
    slept_ms: u32,
    is_initializing: bool,
}

struct Screen {
    pixels: [[u8; 4]; SCREEN_PIXELS],
    palette: [[u8; 4]; PALETTE_COLORS],
    holds_picture: bool,
    drawn_frames: u32,
}

struct KeyRing {
    events: [KeyEvent; KEY_RING_CAPACITY],
    first: usize,
    len: usize,
}

impl KeyRing {
    fn push(&mut self, event: KeyEvent) {
        if self.len == KEY_RING_CAPACITY {
            return;
        }
        self.events[(self.first + self.len) % KEY_RING_CAPACITY] = event;
        self.len += 1;
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn pop(&mut self) -> Option<KeyEvent> {
        if self.is_empty() {
            return None;
        }
        let event = self.events[self.first];
        self.first = (self.first + 1) % KEY_RING_CAPACITY;
        self.len -= 1;
        Some(event)
    }
}

#[derive(Copy, Clone)]
struct KeyEvent {
    key: u8,
    is_pressed: bool,
}

struct ButtonKey {
    button: u32,
    key: u8,
}

impl ButtonKey {
    const fn new(button: u32, key: u8) -> Self {
        Self { button, key }
    }
}

struct HeldKey {
    scancode: u8,
    button: u32,
}

impl HeldKey {
    const fn new(scancode: u8, button: u32) -> Self {
        Self { scancode, button }
    }
}

// A notch reaches DOOM as one render with its weapon button lit and the next with it dark, so two notches in a row change the
// weapon twice
struct Wheel {
    subpx: i32,
    pending_notches: i32,
    is_lit: bool,
}

impl Wheel {
    fn add(&mut self, dy_subpx: i32, notch_subpx: i32) {
        self.subpx = self.subpx.saturating_add(dy_subpx);
        let notches = self.subpx / notch_subpx;
        self.subpx -= notches * notch_subpx;
        self.pending_notches = self.pending_notches.saturating_add(notches);
    }

    fn calculate_button(&self) -> u32 {
        if self.is_lit {
            return 0;
        }
        match self.pending_notches.signum() {
            1 => BUTTON_NEXT_WEAPON,
            -1 => BUTTON_PREVIOUS_WEAPON,
            _ => 0,
        }
    }

    fn finish_render(&mut self) {
        self.is_lit = !self.is_lit && self.pending_notches != 0;
        if self.is_lit {
            self.pending_notches -= self.pending_notches.signum();
        }
    }

    fn is_pending(&self) -> bool {
        self.pending_notches != 0 || self.is_lit
    }
}

#[rustfmt::skip]
#[repr(C)]
struct DoomHud {
    title         : *const c_char,
    kills         : c_int,
    total_kills   : c_int,
    items         : c_int,
    total_items   : c_int,
    secrets       : c_int,
    total_secrets : c_int,
    level_tics    : c_int,
}

nak_main!(render, heap_size = 10 * MB, title = "DOOM");
