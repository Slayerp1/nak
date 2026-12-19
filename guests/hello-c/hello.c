#include "nak.h"

NAK_MANIFEST("Hello from C", "A counter written in C on nak.h");

static uint32_t clicks;

static uint32_t write_digits(char *out, uint32_t value) {
    char digits[10];
    uint32_t len = 0;
    do {
        digits[len++] = (char)('0' + value % 10);
        value /= 10;
    } while (value != 0);
    for (uint32_t at = 0; at < len; at++) {
        out[at] = digits[len - 1 - at];
    }
    return len;
}

void nak_render(NakFrameContext *frame) {
    uint64_t add = nak_id("add");
    uint64_t reset = nak_id("reset");
    if (frame->clicked_id == add) {
        clicks++;
    }
    if (frame->clicked_id == reset) {
        clicks = 0;
    }
    char label[24] = "Clicks: ";
    uint32_t len = 8 + write_digits(label + 8, clicks);
    NakUi ui;
    nak_ui_begin(&ui, frame);
    NakUiElement page = {
        .padding = {24, 24, 24, 24},
        .gap = 12,
        .bg_color = NAK_PALETTE_MOCHA_BG,
    };
    nak_ui_open(&ui, page);
    NakUiElement heading = {.font_size = 24, .text_color = NAK_PALETTE_MOCHA_TEXT};
    nak_ui_text_static(&ui, heading, "Hello from C");
    NakUiElement count = {.font_size = 16, .text_color = NAK_PALETTE_MOCHA_TEXT_MUTED};
    nak_ui_text_n(&ui, count, label, len);
    NakUiElement buttons = {.layout_flags = NAK_CONTAINER_ROW | NAK_CROSS(NAK_ALIGN_CENTER), .gap = 8};
    nak_ui_open(&ui, buttons);
    nak_ui_button(&ui, add, "Add one");
    nak_ui_button(&ui, clicks == 0 ? NAK_DISABLED_ID : reset, "Reset");
    nak_ui_close(&ui);
    nak_ui_close(&ui);
    nak_ui_end(&ui);
}
