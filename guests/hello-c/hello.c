#include "nak.h"

NAK_MANIFEST("Hello from C", "A counter written in C on nak.h");

static uint32_t clicks;

void nak_render(NakFrameContext *frame) {
    uint64_t add = nak_id("add");
    if (frame->clicked_id == add) {
        clicks++;
    }
    NakUi ui;
    nak_ui_begin(&ui, frame);
    NakUiElement page = {
        .padding = {24, 24, 24, 24},
        .gap = 12,
        .bg_color = NAK_THEME_MOCHA_BG,
    };
    nak_ui_open(&ui, page);
    NakUiElement heading = {.font_size = 24, .text_color = NAK_THEME_MOCHA_TEXT};
    nak_ui_text(&ui, heading, "Hello from C");
    NakUiElement count = {.font_size = 16, .text_color = NAK_THEME_MOCHA_TEXT_MUTED};
    nak_ui_text_u32(&ui, count, clicks);
    nak_ui_button(&ui, add, "Add one");
    nak_ui_close(&ui);
    nak_ui_end(&ui);
}
