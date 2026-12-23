#ifndef NAK_H
#define NAK_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define NAK_CHECK(name, condition) typedef char nak_check_##name[(condition) ? 1 : -1]

#define NAK_UI_DEPTH     64
#define NAK_EXT_WORDS    1024
#define NAK_SQE_CAP      16
#define NAK_MIB          (1024u * 1024u)
#define NAK_MAIN(align)  ((uint32_t)(align) << NAK_MAIN_ALIGN_SHIFT)
#define NAK_CROSS(align) ((uint32_t)(align) << NAK_CROSS_ALIGN_SHIFT)

#define NAK_PALETTE_MOCHA_BG             0x11111BFFu
#define NAK_PALETTE_MOCHA_CARD           0x181825FFu
#define NAK_PALETTE_MOCHA_SURFACE        0x1E1E2EFFu
#define NAK_PALETTE_MOCHA_SURFACE_HOVER  0x313244FFu
#define NAK_PALETTE_MOCHA_SURFACE_ACTIVE 0x45475AFFu
#define NAK_PALETTE_MOCHA_BORDER         0x585B70FFu
#define NAK_PALETTE_MOCHA_TEXT           0xCDD6F4FFu
#define NAK_PALETTE_MOCHA_TEXT_MUTED     0xA6ADC8FFu
#define NAK_PALETTE_MOCHA_PRIMARY        0x89B4FAFFu
#define NAK_PALETTE_MOCHA_PRIMARY_HOVER  0xB4BEFEFFu
#define NAK_PALETTE_MOCHA_PRIMARY_ACTIVE 0x74C7ECFFu
#define NAK_PALETTE_MOCHA_ON_PRIMARY     0x11111BFFu
#define NAK_PALETTE_MOCHA_ACCENT         0x89B4FAFFu
#define NAK_PALETTE_MOCHA_ACCENT_HOVER   0xB4BEFEFFu
#define NAK_PALETTE_MOCHA_SUCCESS        0xA6E3A1FFu
#define NAK_PALETTE_MOCHA_WARNING        0xF9E2AFFFu
#define NAK_PALETTE_MOCHA_DANGER         0xF38BA8FFu

#define NAK_CONTAINER_MODE_MASK          15u
#define NAK_CONTAINER_COL                0u
#define NAK_CONTAINER_ROW                1u
#define NAK_CONTAINER_WRAP_GREEDY        2u
#define NAK_CONTAINER_WRAP_MASONRY       3u
#define NAK_CONTAINER_WRAP_STACK         4u
#define NAK_CONTAINER_WRAP_COLUMNS       5u
#define NAK_CONTAINER_PARAGRAPH          6u
#define NAK_CONTAINER_TABLE              7u
#define NAK_MAIN_ALIGN_SHIFT             4u
#define NAK_MAIN_ALIGN_MASK              48u
#define NAK_LAYOUT_SCROLL_Y              64u
#define NAK_LAYOUT_SCROLL_X              128u
#define NAK_CROSS_ALIGN_SHIFT            8u
#define NAK_CROSS_ALIGN_MASK             768u
#define NAK_ALIGN_START                  0u
#define NAK_ALIGN_CENTER                 1u
#define NAK_ALIGN_END                    2u
#define NAK_ALIGN_SPACE_BETWEEN          3u
#define NAK_ALIGN_BASELINE               3u
#define NAK_PLACEMENT_SHIFT              10u
#define NAK_PLACEMENT_MASK               0x1C00u
#define NAK_PLACEMENT_FLOW               0u
#define NAK_PLACEMENT_OVERLAY            1u
#define NAK_PLACEMENT_STICKY_Y           2u
#define NAK_PLACEMENT_STICKY_X           4u
#define NAK_PLACEMENT_STICKY_XY          6u
#define NAK_PLACEMENT_TOP_LAYER          5u
#define NAK_PLACEMENT_TOP_LAYER_HOVER    7u
#define NAK_LAYOUT_STICK_TO_BOTTOM       0x2000u
#define NAK_LAYOUT_EXPAND_W              0x4000u
#define NAK_LAYOUT_EXPAND_H              0x8000u
#define NAK_LAYOUT_WIDTH_PERMILLE        0x10000u
#define NAK_LAYOUT_HEIGHT_PERMILLE       0x20000u
#define NAK_ANCHOR_INLINE_END            0x40000u
#define NAK_ANCHOR_BLOCK_END             0x80000u
#define NAK_ANCHOR_CENTER_INLINE         0x100000u
#define NAK_ANCHOR_CENTER_BLOCK          0x200000u
#define NAK_LAYER_SIDE_MASK              0xC0000u
#define NAK_LAYER_SIDE_BLOCK_END         0u
#define NAK_LAYER_SIDE_BLOCK_START       0x40000u
#define NAK_LAYER_SIDE_INLINE_END        0x80000u
#define NAK_LAYER_SIDE_INLINE_START      0xC0000u
#define NAK_LAYER_ALIGN_MASK             0x300000u
#define NAK_LAYER_ALIGN_START            0u
#define NAK_LAYER_ALIGN_CENTER           0x100000u
#define NAK_LAYER_ALIGN_END              0x200000u
#define NAK_LAYER_ALIGN_INSIDE           0x300000u
#define NAK_LAYER_AT_CONTEXT_POINT       0x340000u
#define NAK_WATCH_SHIFT                  22u
#define NAK_WATCH_MASK                   0xC00000u
#define NAK_WATCH_NONE                   0u
#define NAK_WATCH_SIZE_AND_VISIBILITY    1u
#define NAK_WATCH_SCROLL                 2u
#define NAK_LEAF_KIND_SHIFT              24u
#define NAK_LEAF_KIND_MASK               0x3000000u
#define NAK_LEAF_BOX                     0u
#define NAK_LEAF_TEXT_INPUT              1u
#define NAK_LEAF_PIXELS                  2u
#define NAK_LAYOUT_TEXT_WRAP             0x4000000u
#define NAK_LAYOUT_NO_SELECT             0x8000000u
#define NAK_LAYOUT_OPTIONAL              0x10000000u
#define NAK_LAYOUT_HIDE_SCROLLBAR        0x20000000u
#define NAK_LAYOUT_HOST_VIRTUAL          0x40000000u
#define NAK_LAYOUT_HOST_SIZED            0x80000000u
#define NAK_FONT_PX_MASK                 1023u
#define NAK_DEFAULT_FONT_PX              14u
#define NAK_FONT_BOLD                    1024u
#define NAK_FONT_ITALIC                  2048u
#define NAK_FONT_MONO                    0x1000u
#define NAK_FONT_UNDERLINE               0x2000u
#define NAK_FONT_STRIKETHROUGH           0x4000u
#define NAK_FONT_ELLIPSIS                0x8000u
#define NAK_ROLE_NONE                    0u
#define NAK_ROLE_BUTTON                  1u
#define NAK_ROLE_LINK                    2u
#define NAK_ROLE_TEXT_INPUT              3u
#define NAK_ROLE_CHECKBOX                4u
#define NAK_ROLE_SWITCH                  5u
#define NAK_ROLE_TAB                     6u
#define NAK_ROLE_HEADING                 7u
#define NAK_ROLE_DIALOG                  8u
#define NAK_ROLE_BANNER                  9u
#define NAK_ROLE_PROGRESS                10u
#define NAK_ROLE_IMAGE                   11u
#define NAK_ROLE_RADIO                   12u
#define NAK_ROLE_RADIO_GROUP             13u
#define NAK_ROLE_SLIDER                  14u
#define NAK_ROLE_MENU                    15u
#define NAK_ROLE_MENU_ITEM               16u
#define NAK_ROLE_LISTBOX                 17u
#define NAK_ROLE_OPTION                  18u
#define NAK_ROLE_TOOLTIP                 19u
#define NAK_ROLE_TABLE                   20u
#define NAK_ROLE_ROW                     21u
#define NAK_ROLE_HEADER_ROW              22u
#define NAK_ROLE_LIST                    23u
#define NAK_ROLE_LIST_ITEM               24u
#define NAK_ROLE_QUOTE                   25u
#define NAK_ROLE_CODE                    26u
#define NAK_MAX_ROLE                     26u
#define NAK_DIR_MASK                     3u
#define NAK_DIR_INHERIT                  0u
#define NAK_DIR_LTR                      1u
#define NAK_DIR_RTL                      2u
#define NAK_DIR_AUTO                     3u
#define NAK_HEADING_LEVEL_SHIFT          2u
#define NAK_HEADING_LEVEL_MASK           28u
#define NAK_MAX_HEADING_LEVEL            6u
#define NAK_ALIGN_SIDE_MASK              96u
#define NAK_ALIGN_SIDE_LEFT              32u
#define NAK_ALIGN_SIDE_RIGHT             64u
#define NAK_ALIGN_SIDE_CENTER            96u
#define NAK_DIR_LEVEL_SIDE_RESERVED_BITS 128u
#define NAK_A11Y_DISABLED                1u
#define NAK_A11Y_TOGGLED                 2u
#define NAK_A11Y_SELECTED                4u
#define NAK_A11Y_EXPANDED                8u
#define NAK_A11Y_INVALID                 16u
#define NAK_A11Y_READ_ONLY               32u
#define NAK_A11Y_PASSWORD                64u
#define NAK_A11Y_MODAL                   128u
#define NAK_A11Y_LIVE                    256u
#define NAK_A11Y_BUSY                    512u
#define NAK_A11Y_TOOLTIP_WHEN_CUT        1024u
#define NAK_A11Y_TAKES_POINTER           2048u
#define NAK_A11Y_EXPANDABLE              4096u
#define NAK_A11Y_TAKES_RIGHT_CLICK       8192u
#define NAK_A11Y_SELECTS_ON_FOCUS        16384u
#define NAK_A11Y_KNOWN_BITS              32767u
#define NAK_MAX_EXT_WORDS                0x400000u
#define NAK_EXT_HOVER_PAINT              1u
#define NAK_EXT_ACTIVE_PAINT             2u
#define NAK_EXT_HOVER_FIELDS_SHIFT       2u
#define NAK_EXT_ACTIVE_FIELDS_SHIFT      8u
#define NAK_EXT_PAINT_BG                 1u
#define NAK_EXT_PAINT_BORDER_COLOR       2u
#define NAK_EXT_PAINT_TEXT_COLOR         4u
#define NAK_EXT_PAINT_RADIUS             8u
#define NAK_EXT_PAINT_BORDER_WIDTH       16u
#define NAK_EXT_PAINT_SHADOW             32u
#define NAK_EXT_SIZING                   0x4000u
#define NAK_EXT_CQ_LERP                  0x8000u
#define NAK_CQ_LERP_LINEAR               1u
#define NAK_CQ_LERP_PADDING              2u
#define NAK_CQ_LERP_GAP                  4u
#define NAK_CQ_LERP_FONT_SIZE            8u
#define NAK_CQ_LERP_RADIUS               16u
#define NAK_CQ_LERP_SHADOW               32u
#define NAK_CQ_LERP_WIDTH                64u
#define NAK_CQ_LERP_HEIGHT               128u
#define NAK_CQ_LERP_LENGTH_FLAGS         254u
#define NAK_CQ_LERP_FLAGS_SHIFT          24u
#define NAK_EXT_OFFSET                   0x10000u
#define NAK_EXT_CQ_TRACK                 0x20000u
#define NAK_EXT_VIRTUAL_LIST             0x40000u
#define NAK_EXT_IMAGE                    0x80000u
#define NAK_IMAGE_FIT_CONTAIN            0u
#define NAK_IMAGE_FIT_COVER              1u
#define NAK_IMAGE_FIT_FILL               2u
#define NAK_IMAGE_FIT_SCALE_DOWN         3u
#define NAK_IMAGE_FIT_NONE               4u
#define NAK_IMAGE_FIT_MASK               7u
#define NAK_IMAGE_PIXELATED              8u
#define NAK_IMAGE_SOURCE_SHIFT           4u
#define NAK_IMAGE_SOURCE_MASK            48u
#define NAK_IMAGE_SOURCE_PATH            1u
#define NAK_IMAGE_TRANSPARENCY_SHIFT     8u
#define NAK_IMAGE_MODE_BITS              0xFF0Fu
#define NAK_EXT_DRAG_CAPTURE             0x100000u
#define NAK_EXT_CURSOR_SHIFT             21u
#define NAK_EXT_CURSOR_MASK              0x1E00000u
#define NAK_CURSOR_AUTO                  0u
#define NAK_CURSOR_DEFAULT               1u
#define NAK_CURSOR_POINTER               2u
#define NAK_CURSOR_TEXT                  3u
#define NAK_CURSOR_COL_RESIZE            4u
#define NAK_CURSOR_ROW_RESIZE            5u
#define NAK_CURSOR_NWSE_RESIZE           6u
#define NAK_CURSOR_NESW_RESIZE           7u
#define NAK_CURSOR_MOVE                  8u
#define NAK_CURSOR_GRAB                  9u
#define NAK_CURSOR_GRABBING              10u
#define NAK_CURSOR_CROSSHAIR             11u
#define NAK_CURSOR_NOT_ALLOWED           12u
#define NAK_MAX_CURSOR                   12u
#define NAK_EXT_BORDER_SIDES_SHIFT       25u
#define NAK_EXT_BORDER_SIDES_MASK        0x1E000000u
#define NAK_EXT_OFFSET_X_PERMILLE        0x20000000u
#define NAK_EXT_OFFSET_Y_PERMILLE        0x40000000u
#define NAK_EXT_MORE                     0x80000000u
#define NAK_EXT_LINK                     1u
#define NAK_EXT_KEEPS_SCROLL             2u
#define NAK_EXT_LABEL_FOR                4u
#define NAK_EXT_SLIDER                   8u
#define NAK_SLIDER_KEY_NONE              0xFFFFu
#define NAK_EXT_COLOR_FIELD              16u
#define NAK_COLOR_FIELD_SQUARE           0u
#define NAK_COLOR_FIELD_HUE              1u
#define NAK_COLOR_FIELD_ALPHA            2u
#define NAK_EXT_MORE_BITS                31u
#define NAK_BORDER_TOP                   1u
#define NAK_BORDER_RIGHT                 2u
#define NAK_BORDER_BOTTOM                4u
#define NAK_BORDER_LEFT                  8u
#define NAK_MAX_OFFSET_PX                536870912
#define NAK_MAX_OFFSET_PERMILLE          10000
#define NAK_MAX_VIEW_PERMILLE            1000u
#define NAK_MAX_VIRTUAL_PX               0x20000000u
#define NAK_EXT_MASK_BITS                0xFFFFFFFFu
#define NAK_EXT_PAINT_BLOCK_WORDS        4u
#define NAK_EXT_SIZING_BLOCK_WORDS       4u
#define NAK_EXT_SIZING_W_WEIGHT_SHIFT    16u
#define NAK_EXT_SIZING_H_WEIGHT_SHIFT    24u
#define NAK_EXT_CQ_LERP_BLOCK_WORDS      6u
#define NAK_EXT_OFFSET_BLOCK_WORDS       2u
#define NAK_EXT_CQ_TRACK_BLOCK_WORDS     2u
#define NAK_EXT_VIRTUAL_LIST_BLOCK_WORDS 2u
#define NAK_EXT_IMAGE_BLOCK_WORDS        4u
#define NAK_EXT_LINK_BLOCK_WORDS         2u
#define NAK_EXT_LABEL_FOR_BLOCK_WORDS    2u
#define NAK_EXT_SLIDER_BLOCK_WORDS       2u
#define NAK_EXT_COLOR_FIELD_BLOCK_WORDS  2u
#define NAK_MAX_EXT_RECORD_WORDS         38u
#define NAK_TEXT_INPUT_HEADER_BYTES      4u
#define NAK_DISABLED_ID                  0xFFFFFFFFFFFFFFFFull

#define NAK_FRAME_CONTEXT_BYTES          256u
#define NAK_FRAME_ELEMENTS_OFFSET        256u
#define NAK_FRAME_HOVER_IDS              6u
#define NAK_MAX_HOST_INPUT_DIVISOR       4u
#define NAK_HOST_INPUT_ALIGN             8u
#define NAK_DEFAULT_SCALE_PERMILLE       1000u
#define NAK_WATCH_FLAG_VISIBLE           1u
#define NAK_FRAME_INPUT_HAS_CAPTURE      1u
#define NAK_FRAME_INPUT_TEXT_EDITED      2u
#define NAK_FRAME_INPUT_TEXT_SUBMITTED   4u
#define NAK_FRAME_INPUT_HIDDEN           8u
#define NAK_FRAME_INPUT_SHOWN            16u
#define NAK_FRAME_INPUT_ROUTE_CHANGED    32u
#define NAK_FRAME_INPUT_CLOSING          64u
#define NAK_FRAME_INPUT_FILES_CHANGED    128u
#define NAK_FRAME_INPUT_RIGHT_CLICK      256u
#define NAK_FRAME_INPUT_USER_PALETTE     512u
#define NAK_FRAME_OUTPUT_ARENA_OVERFLOW  1u
#define NAK_FRAME_OUTPUT_REQUEST_REDRAW  2u
#define NAK_FRAME_OUTPUT_REQUEST_CAPTURE 4u
#define NAK_FRAME_OUTPUT_HOVER_WAKE      8u
#define NAK_FRAME_OUTPUT_HOLD            16u
#define NAK_MAX_HOLD_US                  0x3D090ull
#define NAK_FRAME_OUTPUT_UNSAVED_WORK    32u
#define NAK_FRAME_OUTPUT_USER_PALETTE    64u
#define NAK_FRAME_OUTPUT_ACTIVE_BITS     95u

#define NAK_EVENT_KEY_DOWN           1u
#define NAK_EVENT_KEY_UP             2u
#define NAK_EVENT_TEXT_COMMITTED     3u
#define NAK_EVENT_POINTER            4u
#define NAK_EVENT_WHEEL              5u
#define NAK_EVENT_ENVIRONMENT        6u
#define NAK_EVENT_GAMEPAD            7u
#define NAK_EVENT_DROP               8u
#define NAK_EVENT_DISMISSED          9u
#define NAK_EVENT_VALUE_CHANGED      10u
#define NAK_POINTER_KIND_MOUSE       0u
#define NAK_POINTER_KIND_TOUCH       1u
#define NAK_POINTER_KIND_PEN         2u
#define NAK_POINTER_BUTTON_PRIMARY   1u
#define NAK_POINTER_BUTTON_SECONDARY 2u
#define NAK_POINTER_BUTTON_MIDDLE    4u
#define NAK_POINTER_BUTTON_BACK      8u
#define NAK_POINTER_BUTTON_FORWARD   16u
#define NAK_POINTER_ACTION_MOVE      0u
#define NAK_POINTER_ACTION_DOWN      1u
#define NAK_POINTER_ACTION_UP        2u
#define NAK_POINTER_ACTION_ENTER     3u
#define NAK_POINTER_ACTION_LEAVE     4u
#define NAK_POINTER_ACTION_CANCEL    5u
#define NAK_SUBPX_PER_UNIT           16
#define NAK_WHEEL_UNIT_PIXEL         0u
#define NAK_WHEEL_UNIT_LINE          1u
#define NAK_WHEEL_UNIT_PAGE          2u
#define NAK_ENV_DARK                 1u
#define NAK_ENV_REDUCED_MOTION       2u
#define NAK_ENV_HIGH_CONTRAST        4u

#define NAK_MAX_SQES                    256u
#define NAK_MAX_WAITING_CQES            1024u
#define NAK_MAX_IN_FLIGHT_OPS           128u
#define NAK_MAX_OPEN_STREAMS            32u
#define NAK_MAX_TIMEOUT_MS              0x1D4C0u
#define NAK_OP_QUERY                    1u
#define NAK_OP_ACTION                   2u
#define NAK_OP_STREAM_OPEN              3u
#define NAK_OP_STREAM_READ              4u
#define NAK_OP_CANCEL                   5u
#define NAK_OP_NAVIGATE_ROUTE           6u
#define NAK_OP_SCROLL_INTO_VIEW         7u
#define NAK_OP_LOG_INFO                 8u
#define NAK_OP_LOG_WARNING              9u
#define NAK_OP_LOG_ERROR                10u
#define NAK_MAX_LOG_BYTES               1024u
#define NAK_SQE_NO_0RTT                 1u
#define NAK_SQE_REPLACE_ROUTE           2u
#define NAK_SQE_DROP_ERROR_BODY         4u
#define NAK_SQE_QUIC_ONLY               8u
#define NAK_SQE_SCROLL_START            16u
#define NAK_CQE_MORE                    1u
#define NAK_CQE_0RTT_USED               2u
#define NAK_CQE_UTF8                    4u
#define NAK_CQE_DEGRADED                8u
#define NAK_CQE_OUTCOME_OK              0u
#define NAK_CQE_OUTCOME_APP_ERROR       1u
#define NAK_CQE_OUTCOME_TRANSPORT_ERROR 2u
#define NAK_CQE_OUTCOME_CANCELLED       3u

#define NAK_KEY_MOD_SHIFT       1u
#define NAK_KEY_MOD_CTRL        2u
#define NAK_KEY_MOD_ALT         4u
#define NAK_KEY_MOD_SUPER       8u
#define NAK_KEY_NAMED_BIT       0x80000000u
#define NAK_KEY_A               4u
#define NAK_KEY_B               5u
#define NAK_KEY_C               6u
#define NAK_KEY_D               7u
#define NAK_KEY_E               8u
#define NAK_KEY_F               9u
#define NAK_KEY_G               10u
#define NAK_KEY_H               11u
#define NAK_KEY_I               12u
#define NAK_KEY_J               13u
#define NAK_KEY_K               14u
#define NAK_KEY_L               15u
#define NAK_KEY_M               16u
#define NAK_KEY_N               17u
#define NAK_KEY_O               18u
#define NAK_KEY_P               19u
#define NAK_KEY_Q               20u
#define NAK_KEY_R               21u
#define NAK_KEY_S               22u
#define NAK_KEY_T               23u
#define NAK_KEY_U               24u
#define NAK_KEY_V               25u
#define NAK_KEY_W               26u
#define NAK_KEY_X               27u
#define NAK_KEY_Y               28u
#define NAK_KEY_Z               29u
#define NAK_KEY_DIGIT_1         30u
#define NAK_KEY_DIGIT_2         31u
#define NAK_KEY_DIGIT_3         32u
#define NAK_KEY_DIGIT_4         33u
#define NAK_KEY_DIGIT_5         34u
#define NAK_KEY_DIGIT_6         35u
#define NAK_KEY_DIGIT_7         36u
#define NAK_KEY_DIGIT_8         37u
#define NAK_KEY_DIGIT_9         38u
#define NAK_KEY_DIGIT_0         39u
#define NAK_KEY_ENTER           40u
#define NAK_KEY_ESCAPE          41u
#define NAK_KEY_BACKSPACE       42u
#define NAK_KEY_TAB             43u
#define NAK_KEY_SPACE           44u
#define NAK_KEY_MINUS           45u
#define NAK_KEY_EQUAL           46u
#define NAK_KEY_BRACKET_LEFT    47u
#define NAK_KEY_BRACKET_RIGHT   48u
#define NAK_KEY_BACKSLASH       49u
#define NAK_KEY_SEMICOLON       51u
#define NAK_KEY_QUOTE           52u
#define NAK_KEY_BACKQUOTE       53u
#define NAK_KEY_COMMA           54u
#define NAK_KEY_PERIOD          55u
#define NAK_KEY_SLASH           56u
#define NAK_KEY_CAPS_LOCK       57u
#define NAK_KEY_F1              58u
#define NAK_KEY_F2              59u
#define NAK_KEY_F3              60u
#define NAK_KEY_F4              61u
#define NAK_KEY_F5              62u
#define NAK_KEY_F6              63u
#define NAK_KEY_F7              64u
#define NAK_KEY_F8              65u
#define NAK_KEY_F9              66u
#define NAK_KEY_F10             67u
#define NAK_KEY_F11             68u
#define NAK_KEY_F12             69u
#define NAK_KEY_PRINT_SCREEN    70u
#define NAK_KEY_SCROLL_LOCK     71u
#define NAK_KEY_PAUSE           72u
#define NAK_KEY_INSERT          73u
#define NAK_KEY_HOME            74u
#define NAK_KEY_PAGE_UP         75u
#define NAK_KEY_DELETE          76u
#define NAK_KEY_END             77u
#define NAK_KEY_PAGE_DOWN       78u
#define NAK_KEY_ARROW_RIGHT     79u
#define NAK_KEY_ARROW_LEFT      80u
#define NAK_KEY_ARROW_DOWN      81u
#define NAK_KEY_ARROW_UP        82u
#define NAK_KEY_NUM_LOCK        83u
#define NAK_KEY_NUMPAD_DIVIDE   84u
#define NAK_KEY_NUMPAD_MULTIPLY 85u
#define NAK_KEY_NUMPAD_SUBTRACT 86u
#define NAK_KEY_NUMPAD_ADD      87u
#define NAK_KEY_NUMPAD_ENTER    88u
#define NAK_KEY_NUMPAD_1        89u
#define NAK_KEY_NUMPAD_2        90u
#define NAK_KEY_NUMPAD_3        91u
#define NAK_KEY_NUMPAD_4        92u
#define NAK_KEY_NUMPAD_5        93u
#define NAK_KEY_NUMPAD_6        94u
#define NAK_KEY_NUMPAD_7        95u
#define NAK_KEY_NUMPAD_8        96u
#define NAK_KEY_NUMPAD_9        97u
#define NAK_KEY_NUMPAD_0        98u
#define NAK_KEY_NUMPAD_DECIMAL  99u
#define NAK_KEY_INTL_BACKSLASH  100u
#define NAK_KEY_CONTEXT_MENU    101u
#define NAK_KEY_NUMPAD_EQUAL    103u
#define NAK_KEY_F13             104u
#define NAK_KEY_F14             105u
#define NAK_KEY_F15             106u
#define NAK_KEY_F16             107u
#define NAK_KEY_F17             108u
#define NAK_KEY_F18             109u
#define NAK_KEY_F19             110u
#define NAK_KEY_F20             111u
#define NAK_KEY_F21             112u
#define NAK_KEY_F22             113u
#define NAK_KEY_F23             114u
#define NAK_KEY_F24             115u
#define NAK_KEY_NUMPAD_COMMA    133u
#define NAK_KEY_INTL_RO         135u
#define NAK_KEY_KANA_MODE       136u
#define NAK_KEY_INTL_YEN        137u
#define NAK_KEY_CONVERT         138u
#define NAK_KEY_NON_CONVERT     139u
#define NAK_KEY_LANG1           144u
#define NAK_KEY_LANG2           145u
#define NAK_KEY_CONTROL_LEFT    224u
#define NAK_KEY_SHIFT_LEFT      225u
#define NAK_KEY_ALT_LEFT        226u
#define NAK_KEY_SUPER_LEFT      227u
#define NAK_KEY_CONTROL_RIGHT   228u
#define NAK_KEY_SHIFT_RIGHT     229u
#define NAK_KEY_ALT_RIGHT       230u
#define NAK_KEY_SUPER_RIGHT     231u

#define NAK_ICON_COUNT         25u
#define NAK_ICON_CLOSE         "\xEE\x80\x80"
#define NAK_ICON_MENU          "\xEE\x80\x81"
#define NAK_ICON_RELOAD        "\xEE\x80\x82"
#define NAK_ICON_SPLIT         "\xEE\x80\x83"
#define NAK_ICON_DEVTOOLS      "\xEE\x80\x84"
#define NAK_ICON_WARNING       "\xEE\x80\x85"
#define NAK_ICON_NEW_VIEW      "\xEE\x80\x86"
#define NAK_ICON_SETTINGS      "\xEE\x80\x87"
#define NAK_ICON_LICENSES      "\xEE\x80\x88"
#define NAK_ICON_MINUS         "\xEE\x80\x89"
#define NAK_ICON_PLUS          "\xEE\x80\x8A"
#define NAK_ICON_CHECK         "\xEE\x80\x8B"
#define NAK_ICON_RESIZE_CORNER "\xEE\x80\x8C"
#define NAK_ICON_RESIZE_X      "\xEE\x80\x8D"
#define NAK_ICON_RESIZE_Y      "\xEE\x80\x8E"
#define NAK_ICON_CHEVRON_RIGHT "\xEE\x80\x8F"
#define NAK_ICON_CHEVRON_DOWN  "\xEE\x80\x90"
#define NAK_ICON_INFO          "\xEE\x80\x91"
#define NAK_ICON_ARROW_LEFT    "\xEE\x80\x92"
#define NAK_ICON_ARROW_RIGHT   "\xEE\x80\x93"
#define NAK_ICON_EXTERNAL_LINK "\xEE\x80\x94"
#define NAK_ICON_LIST          "\xEE\x80\x95"
#define NAK_ICON_TEMPLATE      "\xEE\x80\x96"
#define NAK_ICON_HEART         "\xEE\x80\x97"
#define NAK_ICON_COMMENT       "\xEE\x80\x98"

#define NAK_ID_PLAIN_MASK 0x7FFFFFFFFFFFFFFFull

#define NAK_MAX_TITLE_BYTES           128u
#define NAK_MAX_DESCRIPTION_BYTES     512u
#define NAK_KNOWN_PERMISSIONS_MASK    0u
#define NAK_MANIFEST_PREFETCH_ROUTE   1u
#define NAK_MANIFEST_PREFERS_APP_MODE 2u
#define NAK_KNOWN_MANIFEST_FLAGS      3u
#define NAK_OS_PAGE_BYTES             0x4000u
#define NAK_DEFAULT_STACK_BYTES       0x40000u
#define NAK_DEFAULT_FRAME_ARENA_BYTES 0x100000u
#define NAK_DEFAULT_HEAP_BYTES        0x100000u
#define NAK_MAX_STACK_BYTES           0x400000u
#define NAK_MIN_FRAME_ARENA_BYTES     0x10000u
#define NAK_MAX_FRAME_ARENA_BYTES     0x1000000u
#define NAK_MAX_HEAP_BYTES            0x4000000u

#define NAK_ABI_VERSION     2u
#define NAK_MIN_ABI_VERSION 1u
typedef struct __attribute__((aligned(64))) NakFrameContext {
    uint16_t viewport_width;
    uint16_t viewport_height;
    uint16_t scale_permille;
    uint16_t modifiers;
    int16_t pointer_x;
    int16_t pointer_y;
    uint32_t input_flags;
    uint64_t pressed_id;
    uint64_t clicked_id;
    uint64_t focused_id;
    uint64_t timestamp_us;
    uint32_t frame_arena_offset;
    uint32_t frame_arena_size;
    uint32_t heap_offset;
    uint32_t heap_size;
    uint64_t hover_ids[NAK_FRAME_HOVER_IDS];
    uint32_t route_offset;
    uint32_t route_len;
    uint32_t events_offset;
    uint32_t events_count;
    uint32_t output_flags;
    uint32_t element_count;
    uint32_t frame_bytes_used;
    uint32_t ext_offset;
    uint32_t ext_count;
    uint32_t sqe_offset;
    uint16_t valid_w_min;
    uint16_t valid_w_end;
    uint16_t valid_h_min;
    uint16_t valid_h_end;
    uint64_t redraw_at_us;
    uint64_t wake_at_us;
    uint64_t requested_focus_id;
    uint32_t title_offset;
    uint16_t title_len;
    uint16_t sqe_count;
    uint64_t scancodes_down[4];
    uint32_t cqe_offset;
    uint32_t cqe_count;
    uint32_t watch_offset;
    uint32_t watch_count;
    uint64_t wall_clock_ms;
    uint32_t host_input_bytes;
    uint16_t env_flags;
    uint16_t reserved_in;
} NakFrameContext;

typedef struct __attribute__((aligned(8))) NakUiElement {
    uint64_t id;
    uint32_t parent_index;
    uint32_t layout_flags;
    uint32_t text_offset;
    uint32_t text_len;
    uint16_t width;
    uint16_t height;
    uint16_t padding[4];
    uint16_t font_size;
    uint16_t gap;
    uint32_t bg_color;
    uint32_t border_color;
    uint32_t text_color;
    uint16_t corner_radius;
    uint8_t border_width;
    uint8_t shadow_blur;
    uint32_t ext_index;
    uint8_t role;
    uint8_t dir_level_side;
    uint16_t a11y_flags;
} NakUiElement;

typedef struct __attribute__((aligned(8))) NakTextSplice {
    uint64_t field_id;
    uint32_t base_len;
    uint32_t start;
    uint32_t removed;
    uint32_t inserted_len;
} NakTextSplice;

typedef struct __attribute__((aligned(8))) NakRightClickInput {
    uint64_t right_clicked_id;
    uint64_t right_pressed_id;
    uint64_t context_menu_id;
} NakRightClickInput;

typedef struct NakUserPaletteInput {
    uint32_t colors[17];
    uint32_t count;
} NakUserPaletteInput;

typedef struct __attribute__((aligned(8))) NakWatchEntry {
    uint64_t id;
    uint64_t anchor_id;
    int32_t x;
    int32_t y;
    uint32_t width;
    uint32_t height;
    uint32_t content_width;
    uint32_t content_height;
    int32_t scroll_x;
    int32_t scroll_y;
    int32_t anchor_offset;
    uint32_t rendered_height;
    uint16_t dev_inner_width;
    uint16_t dev_inner_height;
    uint32_t flags;
} NakWatchEntry;

typedef struct NakKeyEvent {
    uint16_t scancode;
    uint8_t repeat;
    uint8_t reserved0;
    uint32_t logical_key;
    uint32_t reserved[5];
} NakKeyEvent;

typedef struct NakTextCommittedEvent {
    uint32_t text_offset;
    uint32_t text_len;
    uint32_t reserved[5];
} NakTextCommittedEvent;

typedef struct NakPointerEvent {
    int32_t x_subpx;
    int32_t y_subpx;
    int32_t delta_x_subpx;
    int32_t delta_y_subpx;
    uint16_t pointer_id;
    uint8_t pointer_kind;
    uint8_t buttons;
    uint16_t pressure;
    int8_t tilt_x;
    int8_t tilt_y;
    uint8_t action;
    uint8_t button;
    uint16_t reserved0;
} NakPointerEvent;

typedef struct NakWheelEvent {
    int32_t delta_x_subpx;
    int32_t delta_y_subpx;
    uint8_t unit;
    uint8_t reserved0[3];
    uint32_t reserved[4];
} NakWheelEvent;

typedef struct NakEnvironmentEvent {
    uint32_t locale_offset;
    uint32_t locale_len;
    int16_t utc_offset_minutes;
    uint16_t env_flags;
    uint16_t host_abi_version;
    uint16_t reserved0;
    uint32_t reserved[3];
} NakEnvironmentEvent;

typedef struct NakDismissedEvent {
    uint32_t id_low;
    uint32_t id_high;
    uint32_t reserved[5];
} NakDismissedEvent;

typedef struct NakValueEvent {
    uint32_t id_low;
    uint32_t id_high;
    uint32_t value;
    uint32_t reserved[4];
} NakValueEvent;

typedef struct NakInputEvent {
    uint16_t kind;
    uint16_t modifiers;
    union {
        uint32_t words[7];
        NakKeyEvent key;
        NakTextCommittedEvent text_committed;
        NakPointerEvent pointer;
        NakWheelEvent wheel;
        NakEnvironmentEvent environment;
        NakDismissedEvent dismissed;
        NakValueEvent value_changed;
    } payload;
} NakInputEvent;

typedef struct __attribute__((aligned(8))) NakSqe {
    uint64_t user_data;
    uint16_t op;
    uint16_t flags;
    uint32_t handle;
    uint32_t timeout_ms;
    uint32_t path_offset;
    uint32_t path_len;
    uint32_t meta_offset;
    uint32_t meta_len;
    uint32_t send_offset;
    uint32_t send_len;
    uint32_t recv_offset;
    uint32_t recv_len;
    uint16_t content_type;
    uint16_t reserved0;
    uint64_t reserved1;
} NakSqe;

typedef struct __attribute__((aligned(8))) NakCqe {
    uint64_t user_data;
    uint16_t op;
    uint8_t outcome;
    uint8_t reserved;
    uint16_t flags;
    uint16_t content_type;
    uint32_t handle;
    uint32_t bytes_written;
    uint32_t code;
    uint32_t body_len_hint;
} NakCqe;

typedef struct NakManifestSection {
    uint32_t abi_version;
    uint8_t app_id[16];
    uint32_t app_version;
    uint32_t permissions;
    uint32_t stack_size;
    uint32_t frame_arena_size;
    uint32_t heap_size;
    uint32_t flags;
    char title[NAK_MAX_TITLE_BYTES];
    char description[NAK_MAX_DESCRIPTION_BYTES];
} NakManifestSection;

NAK_CHECK(FrameContext_size,               sizeof(NakFrameContext)                       == 256);
NAK_CHECK(FrameContext_align,              __alignof__(NakFrameContext)                  == 64);
NAK_CHECK(FrameContext_viewport_width,     offsetof(NakFrameContext, viewport_width)     == 0);
NAK_CHECK(FrameContext_viewport_height,    offsetof(NakFrameContext, viewport_height)    == 2);
NAK_CHECK(FrameContext_scale_permille,     offsetof(NakFrameContext, scale_permille)     == 4);
NAK_CHECK(FrameContext_modifiers,          offsetof(NakFrameContext, modifiers)          == 6);
NAK_CHECK(FrameContext_pointer_x,          offsetof(NakFrameContext, pointer_x)          == 8);
NAK_CHECK(FrameContext_pointer_y,          offsetof(NakFrameContext, pointer_y)          == 10);
NAK_CHECK(FrameContext_input_flags,        offsetof(NakFrameContext, input_flags)        == 12);
NAK_CHECK(FrameContext_pressed_id,         offsetof(NakFrameContext, pressed_id)         == 16);
NAK_CHECK(FrameContext_clicked_id,         offsetof(NakFrameContext, clicked_id)         == 24);
NAK_CHECK(FrameContext_focused_id,         offsetof(NakFrameContext, focused_id)         == 32);
NAK_CHECK(FrameContext_timestamp_us,       offsetof(NakFrameContext, timestamp_us)       == 40);
NAK_CHECK(FrameContext_frame_arena_offset, offsetof(NakFrameContext, frame_arena_offset) == 48);
NAK_CHECK(FrameContext_frame_arena_size,   offsetof(NakFrameContext, frame_arena_size)   == 52);
NAK_CHECK(FrameContext_heap_offset,        offsetof(NakFrameContext, heap_offset)        == 56);
NAK_CHECK(FrameContext_heap_size,          offsetof(NakFrameContext, heap_size)          == 60);
NAK_CHECK(FrameContext_hover_ids,          offsetof(NakFrameContext, hover_ids)          == 64);
NAK_CHECK(FrameContext_route_offset,       offsetof(NakFrameContext, route_offset)       == 112);
NAK_CHECK(FrameContext_route_len,          offsetof(NakFrameContext, route_len)          == 116);
NAK_CHECK(FrameContext_events_offset,      offsetof(NakFrameContext, events_offset)      == 120);
NAK_CHECK(FrameContext_events_count,       offsetof(NakFrameContext, events_count)       == 124);
NAK_CHECK(FrameContext_output_flags,       offsetof(NakFrameContext, output_flags)       == 128);
NAK_CHECK(FrameContext_element_count,      offsetof(NakFrameContext, element_count)      == 132);
NAK_CHECK(FrameContext_frame_bytes_used,   offsetof(NakFrameContext, frame_bytes_used)   == 136);
NAK_CHECK(FrameContext_ext_offset,         offsetof(NakFrameContext, ext_offset)         == 140);
NAK_CHECK(FrameContext_ext_count,          offsetof(NakFrameContext, ext_count)          == 144);
NAK_CHECK(FrameContext_sqe_offset,         offsetof(NakFrameContext, sqe_offset)         == 148);
NAK_CHECK(FrameContext_valid_w_min,        offsetof(NakFrameContext, valid_w_min)        == 152);
NAK_CHECK(FrameContext_valid_w_end,        offsetof(NakFrameContext, valid_w_end)        == 154);
NAK_CHECK(FrameContext_valid_h_min,        offsetof(NakFrameContext, valid_h_min)        == 156);
NAK_CHECK(FrameContext_valid_h_end,        offsetof(NakFrameContext, valid_h_end)        == 158);
NAK_CHECK(FrameContext_redraw_at_us,       offsetof(NakFrameContext, redraw_at_us)       == 160);
NAK_CHECK(FrameContext_wake_at_us,         offsetof(NakFrameContext, wake_at_us)         == 168);
NAK_CHECK(FrameContext_requested_focus_id, offsetof(NakFrameContext, requested_focus_id) == 176);
NAK_CHECK(FrameContext_title_offset,       offsetof(NakFrameContext, title_offset)       == 184);
NAK_CHECK(FrameContext_title_len,          offsetof(NakFrameContext, title_len)          == 188);
NAK_CHECK(FrameContext_sqe_count,          offsetof(NakFrameContext, sqe_count)          == 190);
NAK_CHECK(FrameContext_scancodes_down,     offsetof(NakFrameContext, scancodes_down)     == 192);
NAK_CHECK(FrameContext_cqe_offset,         offsetof(NakFrameContext, cqe_offset)         == 224);
NAK_CHECK(FrameContext_cqe_count,          offsetof(NakFrameContext, cqe_count)          == 228);
NAK_CHECK(FrameContext_watch_offset,       offsetof(NakFrameContext, watch_offset)       == 232);
NAK_CHECK(FrameContext_watch_count,        offsetof(NakFrameContext, watch_count)        == 236);
NAK_CHECK(FrameContext_wall_clock_ms,      offsetof(NakFrameContext, wall_clock_ms)      == 240);
NAK_CHECK(FrameContext_host_input_bytes,   offsetof(NakFrameContext, host_input_bytes)   == 248);
NAK_CHECK(FrameContext_env_flags,          offsetof(NakFrameContext, env_flags)          == 252);
NAK_CHECK(FrameContext_reserved_in,        offsetof(NakFrameContext, reserved_in)        == 254);

NAK_CHECK(UiElement_size,           sizeof(NakUiElement)                   == 64);
NAK_CHECK(UiElement_align,          __alignof__(NakUiElement)              == 8);
NAK_CHECK(UiElement_id,             offsetof(NakUiElement, id)             == 0);
NAK_CHECK(UiElement_parent_index,   offsetof(NakUiElement, parent_index)   == 8);
NAK_CHECK(UiElement_layout_flags,   offsetof(NakUiElement, layout_flags)   == 12);
NAK_CHECK(UiElement_text_offset,    offsetof(NakUiElement, text_offset)    == 16);
NAK_CHECK(UiElement_text_len,       offsetof(NakUiElement, text_len)       == 20);
NAK_CHECK(UiElement_width,          offsetof(NakUiElement, width)          == 24);
NAK_CHECK(UiElement_height,         offsetof(NakUiElement, height)         == 26);
NAK_CHECK(UiElement_padding,        offsetof(NakUiElement, padding)        == 28);
NAK_CHECK(UiElement_font_size,      offsetof(NakUiElement, font_size)      == 36);
NAK_CHECK(UiElement_gap,            offsetof(NakUiElement, gap)            == 38);
NAK_CHECK(UiElement_bg_color,       offsetof(NakUiElement, bg_color)       == 40);
NAK_CHECK(UiElement_border_color,   offsetof(NakUiElement, border_color)   == 44);
NAK_CHECK(UiElement_text_color,     offsetof(NakUiElement, text_color)     == 48);
NAK_CHECK(UiElement_corner_radius,  offsetof(NakUiElement, corner_radius)  == 52);
NAK_CHECK(UiElement_border_width,   offsetof(NakUiElement, border_width)   == 54);
NAK_CHECK(UiElement_shadow_blur,    offsetof(NakUiElement, shadow_blur)    == 55);
NAK_CHECK(UiElement_ext_index,      offsetof(NakUiElement, ext_index)      == 56);
NAK_CHECK(UiElement_role,           offsetof(NakUiElement, role)           == 60);
NAK_CHECK(UiElement_dir_level_side, offsetof(NakUiElement, dir_level_side) == 61);
NAK_CHECK(UiElement_a11y_flags,     offsetof(NakUiElement, a11y_flags)     == 62);

NAK_CHECK(TextSplice_size,         sizeof(NakTextSplice)                 == 24);
NAK_CHECK(TextSplice_align,        __alignof__(NakTextSplice)            == 8);
NAK_CHECK(TextSplice_field_id,     offsetof(NakTextSplice, field_id)     == 0);
NAK_CHECK(TextSplice_base_len,     offsetof(NakTextSplice, base_len)     == 8);
NAK_CHECK(TextSplice_start,        offsetof(NakTextSplice, start)        == 12);
NAK_CHECK(TextSplice_removed,      offsetof(NakTextSplice, removed)      == 16);
NAK_CHECK(TextSplice_inserted_len, offsetof(NakTextSplice, inserted_len) == 20);

NAK_CHECK(RightClickInput_size,             sizeof(NakRightClickInput)                     == 24);
NAK_CHECK(RightClickInput_align,            __alignof__(NakRightClickInput)                == 8);
NAK_CHECK(RightClickInput_right_clicked_id, offsetof(NakRightClickInput, right_clicked_id) == 0);
NAK_CHECK(RightClickInput_right_pressed_id, offsetof(NakRightClickInput, right_pressed_id) == 8);
NAK_CHECK(RightClickInput_context_menu_id,  offsetof(NakRightClickInput, context_menu_id)  == 16);

NAK_CHECK(UserPaletteInput_size,   sizeof(NakUserPaletteInput)           == 72);
NAK_CHECK(UserPaletteInput_align,  __alignof__(NakUserPaletteInput)      == 4);
NAK_CHECK(UserPaletteInput_colors, offsetof(NakUserPaletteInput, colors) == 0);
NAK_CHECK(UserPaletteInput_count,  offsetof(NakUserPaletteInput, count)  == 68);

NAK_CHECK(WatchEntry_size,             sizeof(NakWatchEntry)                     == 64);
NAK_CHECK(WatchEntry_align,            __alignof__(NakWatchEntry)                == 8);
NAK_CHECK(WatchEntry_id,               offsetof(NakWatchEntry, id)               == 0);
NAK_CHECK(WatchEntry_anchor_id,        offsetof(NakWatchEntry, anchor_id)        == 8);
NAK_CHECK(WatchEntry_x,                offsetof(NakWatchEntry, x)                == 16);
NAK_CHECK(WatchEntry_y,                offsetof(NakWatchEntry, y)                == 20);
NAK_CHECK(WatchEntry_width,            offsetof(NakWatchEntry, width)            == 24);
NAK_CHECK(WatchEntry_height,           offsetof(NakWatchEntry, height)           == 28);
NAK_CHECK(WatchEntry_content_width,    offsetof(NakWatchEntry, content_width)    == 32);
NAK_CHECK(WatchEntry_content_height,   offsetof(NakWatchEntry, content_height)   == 36);
NAK_CHECK(WatchEntry_scroll_x,         offsetof(NakWatchEntry, scroll_x)         == 40);
NAK_CHECK(WatchEntry_scroll_y,         offsetof(NakWatchEntry, scroll_y)         == 44);
NAK_CHECK(WatchEntry_anchor_offset,    offsetof(NakWatchEntry, anchor_offset)    == 48);
NAK_CHECK(WatchEntry_rendered_height,  offsetof(NakWatchEntry, rendered_height)  == 52);
NAK_CHECK(WatchEntry_dev_inner_width,  offsetof(NakWatchEntry, dev_inner_width)  == 56);
NAK_CHECK(WatchEntry_dev_inner_height, offsetof(NakWatchEntry, dev_inner_height) == 58);
NAK_CHECK(WatchEntry_flags,            offsetof(NakWatchEntry, flags)            == 60);

NAK_CHECK(InputEvent_size,      sizeof(NakInputEvent)              == 32);
NAK_CHECK(InputEvent_align,     __alignof__(NakInputEvent)         == 4);
NAK_CHECK(InputEvent_kind,      offsetof(NakInputEvent, kind)      == 0);
NAK_CHECK(InputEvent_modifiers, offsetof(NakInputEvent, modifiers) == 2);
NAK_CHECK(InputEvent_payload,   offsetof(NakInputEvent, payload)   == 4);

NAK_CHECK(KeyEvent_size,        sizeof(NakKeyEvent)                == 28);
NAK_CHECK(KeyEvent_align,       __alignof__(NakKeyEvent)           == 4);
NAK_CHECK(KeyEvent_scancode,    offsetof(NakKeyEvent, scancode)    == 0);
NAK_CHECK(KeyEvent_repeat,      offsetof(NakKeyEvent, repeat)      == 2);
NAK_CHECK(KeyEvent_reserved0,   offsetof(NakKeyEvent, reserved0)   == 3);
NAK_CHECK(KeyEvent_logical_key, offsetof(NakKeyEvent, logical_key) == 4);
NAK_CHECK(KeyEvent_reserved,    offsetof(NakKeyEvent, reserved)    == 8);

NAK_CHECK(TextCommittedEvent_size,        sizeof(NakTextCommittedEvent)                == 28);
NAK_CHECK(TextCommittedEvent_align,       __alignof__(NakTextCommittedEvent)           == 4);
NAK_CHECK(TextCommittedEvent_text_offset, offsetof(NakTextCommittedEvent, text_offset) == 0);
NAK_CHECK(TextCommittedEvent_text_len,    offsetof(NakTextCommittedEvent, text_len)    == 4);
NAK_CHECK(TextCommittedEvent_reserved,    offsetof(NakTextCommittedEvent, reserved)    == 8);

NAK_CHECK(PointerEvent_size,          sizeof(NakPointerEvent)                  == 28);
NAK_CHECK(PointerEvent_align,         __alignof__(NakPointerEvent)             == 4);
NAK_CHECK(PointerEvent_x_subpx,       offsetof(NakPointerEvent, x_subpx)       == 0);
NAK_CHECK(PointerEvent_y_subpx,       offsetof(NakPointerEvent, y_subpx)       == 4);
NAK_CHECK(PointerEvent_delta_x_subpx, offsetof(NakPointerEvent, delta_x_subpx) == 8);
NAK_CHECK(PointerEvent_delta_y_subpx, offsetof(NakPointerEvent, delta_y_subpx) == 12);
NAK_CHECK(PointerEvent_pointer_id,    offsetof(NakPointerEvent, pointer_id)    == 16);
NAK_CHECK(PointerEvent_pointer_kind,  offsetof(NakPointerEvent, pointer_kind)  == 18);
NAK_CHECK(PointerEvent_buttons,       offsetof(NakPointerEvent, buttons)       == 19);
NAK_CHECK(PointerEvent_pressure,      offsetof(NakPointerEvent, pressure)      == 20);
NAK_CHECK(PointerEvent_tilt_x,        offsetof(NakPointerEvent, tilt_x)        == 22);
NAK_CHECK(PointerEvent_tilt_y,        offsetof(NakPointerEvent, tilt_y)        == 23);
NAK_CHECK(PointerEvent_action,        offsetof(NakPointerEvent, action)        == 24);
NAK_CHECK(PointerEvent_button,        offsetof(NakPointerEvent, button)        == 25);
NAK_CHECK(PointerEvent_reserved0,     offsetof(NakPointerEvent, reserved0)     == 26);

NAK_CHECK(WheelEvent_size,          sizeof(NakWheelEvent)                  == 28);
NAK_CHECK(WheelEvent_align,         __alignof__(NakWheelEvent)             == 4);
NAK_CHECK(WheelEvent_delta_x_subpx, offsetof(NakWheelEvent, delta_x_subpx) == 0);
NAK_CHECK(WheelEvent_delta_y_subpx, offsetof(NakWheelEvent, delta_y_subpx) == 4);
NAK_CHECK(WheelEvent_unit,          offsetof(NakWheelEvent, unit)          == 8);
NAK_CHECK(WheelEvent_reserved0,     offsetof(NakWheelEvent, reserved0)     == 9);
NAK_CHECK(WheelEvent_reserved,      offsetof(NakWheelEvent, reserved)      == 12);

NAK_CHECK(EnvironmentEvent_size,               sizeof(NakEnvironmentEvent)                       == 28);
NAK_CHECK(EnvironmentEvent_align,              __alignof__(NakEnvironmentEvent)                  == 4);
NAK_CHECK(EnvironmentEvent_locale_offset,      offsetof(NakEnvironmentEvent, locale_offset)      == 0);
NAK_CHECK(EnvironmentEvent_locale_len,         offsetof(NakEnvironmentEvent, locale_len)         == 4);
NAK_CHECK(EnvironmentEvent_utc_offset_minutes, offsetof(NakEnvironmentEvent, utc_offset_minutes) == 8);
NAK_CHECK(EnvironmentEvent_env_flags,          offsetof(NakEnvironmentEvent, env_flags)          == 10);
NAK_CHECK(EnvironmentEvent_host_abi_version,   offsetof(NakEnvironmentEvent, host_abi_version)   == 12);
NAK_CHECK(EnvironmentEvent_reserved0,          offsetof(NakEnvironmentEvent, reserved0)          == 14);
NAK_CHECK(EnvironmentEvent_reserved,           offsetof(NakEnvironmentEvent, reserved)           == 16);

NAK_CHECK(DismissedEvent_size,     sizeof(NakDismissedEvent)             == 28);
NAK_CHECK(DismissedEvent_align,    __alignof__(NakDismissedEvent)        == 4);
NAK_CHECK(DismissedEvent_id_low,   offsetof(NakDismissedEvent, id_low)   == 0);
NAK_CHECK(DismissedEvent_id_high,  offsetof(NakDismissedEvent, id_high)  == 4);
NAK_CHECK(DismissedEvent_reserved, offsetof(NakDismissedEvent, reserved) == 8);

NAK_CHECK(ValueEvent_size,     sizeof(NakValueEvent)             == 28);
NAK_CHECK(ValueEvent_align,    __alignof__(NakValueEvent)        == 4);
NAK_CHECK(ValueEvent_id_low,   offsetof(NakValueEvent, id_low)   == 0);
NAK_CHECK(ValueEvent_id_high,  offsetof(NakValueEvent, id_high)  == 4);
NAK_CHECK(ValueEvent_value,    offsetof(NakValueEvent, value)    == 8);
NAK_CHECK(ValueEvent_reserved, offsetof(NakValueEvent, reserved) == 12);

NAK_CHECK(Sqe_size,         sizeof(NakSqe)                 == 64);
NAK_CHECK(Sqe_align,        __alignof__(NakSqe)            == 8);
NAK_CHECK(Sqe_user_data,    offsetof(NakSqe, user_data)    == 0);
NAK_CHECK(Sqe_op,           offsetof(NakSqe, op)           == 8);
NAK_CHECK(Sqe_flags,        offsetof(NakSqe, flags)        == 10);
NAK_CHECK(Sqe_handle,       offsetof(NakSqe, handle)       == 12);
NAK_CHECK(Sqe_timeout_ms,   offsetof(NakSqe, timeout_ms)   == 16);
NAK_CHECK(Sqe_path_offset,  offsetof(NakSqe, path_offset)  == 20);
NAK_CHECK(Sqe_path_len,     offsetof(NakSqe, path_len)     == 24);
NAK_CHECK(Sqe_meta_offset,  offsetof(NakSqe, meta_offset)  == 28);
NAK_CHECK(Sqe_meta_len,     offsetof(NakSqe, meta_len)     == 32);
NAK_CHECK(Sqe_send_offset,  offsetof(NakSqe, send_offset)  == 36);
NAK_CHECK(Sqe_send_len,     offsetof(NakSqe, send_len)     == 40);
NAK_CHECK(Sqe_recv_offset,  offsetof(NakSqe, recv_offset)  == 44);
NAK_CHECK(Sqe_recv_len,     offsetof(NakSqe, recv_len)     == 48);
NAK_CHECK(Sqe_content_type, offsetof(NakSqe, content_type) == 52);
NAK_CHECK(Sqe_reserved0,    offsetof(NakSqe, reserved0)    == 54);
NAK_CHECK(Sqe_reserved1,    offsetof(NakSqe, reserved1)    == 56);

NAK_CHECK(Cqe_size,          sizeof(NakCqe)                  == 32);
NAK_CHECK(Cqe_align,         __alignof__(NakCqe)             == 8);
NAK_CHECK(Cqe_user_data,     offsetof(NakCqe, user_data)     == 0);
NAK_CHECK(Cqe_op,            offsetof(NakCqe, op)            == 8);
NAK_CHECK(Cqe_outcome,       offsetof(NakCqe, outcome)       == 10);
NAK_CHECK(Cqe_reserved,      offsetof(NakCqe, reserved)      == 11);
NAK_CHECK(Cqe_flags,         offsetof(NakCqe, flags)         == 12);
NAK_CHECK(Cqe_content_type,  offsetof(NakCqe, content_type)  == 14);
NAK_CHECK(Cqe_handle,        offsetof(NakCqe, handle)        == 16);
NAK_CHECK(Cqe_bytes_written, offsetof(NakCqe, bytes_written) == 20);
NAK_CHECK(Cqe_code,          offsetof(NakCqe, code)          == 24);
NAK_CHECK(Cqe_body_len_hint, offsetof(NakCqe, body_len_hint) == 28);

NAK_CHECK(NakManifestSection_size,             sizeof(NakManifestSection)                     == 684);
NAK_CHECK(NakManifestSection_align,            __alignof__(NakManifestSection)                == 4);
NAK_CHECK(NakManifestSection_abi_version,      offsetof(NakManifestSection, abi_version)      == 0);
NAK_CHECK(NakManifestSection_app_id,           offsetof(NakManifestSection, app_id)           == 4);
NAK_CHECK(NakManifestSection_app_version,      offsetof(NakManifestSection, app_version)      == 20);
NAK_CHECK(NakManifestSection_permissions,      offsetof(NakManifestSection, permissions)      == 24);
NAK_CHECK(NakManifestSection_stack_size,       offsetof(NakManifestSection, stack_size)       == 28);
NAK_CHECK(NakManifestSection_frame_arena_size, offsetof(NakManifestSection, frame_arena_size) == 32);
NAK_CHECK(NakManifestSection_heap_size,        offsetof(NakManifestSection, heap_size)        == 36);
NAK_CHECK(NakManifestSection_flags,            offsetof(NakManifestSection, flags)            == 40);
NAK_CHECK(NakManifestSection_title,            offsetof(NakManifestSection, title)            == 44);
NAK_CHECK(NakManifestSection_description,      offsetof(NakManifestSection, description)      == 172);

#if defined(__GNUC__) && !defined(__clang__)
#define NAK_MEMORY __attribute__((weak, optimize("no-tree-loop-distribute-patterns")))
#else
#define NAK_MEMORY __attribute__((weak))
#endif

#define NAK_MANIFEST_SIZED(version, stack, arena, heap, manifest_flags, title_text, description_text)                  \
    __attribute__((section(".nak_manifest"), used)) static const NakManifestSection nak_manifest = {                    \
        .abi_version = NAK_ABI_VERSION,                                                                                 \
        .app_version = (version),                                                                                      \
        .stack_size = (stack),                                                                                         \
        .frame_arena_size = (arena),                                                                                   \
        .heap_size = (heap),                                                                                           \
        .flags = (manifest_flags),                                                                                     \
        .title = title_text,                                                                                           \
        .description = description_text,                                                                              \
    }

#define NAK_MANIFEST(title_text, description_text)                                                                     \
    NAK_MANIFEST_SIZED(1, NAK_DEFAULT_STACK_BYTES, NAK_DEFAULT_FRAME_ARENA_BYTES, NAK_DEFAULT_HEAP_BYTES, 0,           \
                       title_text, description_text)

typedef uint32_t __attribute__((may_alias)) NakWord;

typedef struct NakUi {
    NakFrameContext *frame;
    uint32_t low;
    uint32_t high;
    uint32_t element_count;
    uint32_t depth;
    uint32_t parents[NAK_UI_DEPTH];
    uint32_t button_paint;
    uint32_t disabled_cursor;
    bool overflow;
    uint32_t output_flags;
    uint64_t redraw_at_us;
    uint64_t wake_at_us;
    uint64_t requested_focus_id;
    uint32_t title_offset;
    uint16_t title_len;
    uint16_t valid_w_min;
    uint16_t valid_w_end;
    uint16_t valid_h_min;
    uint16_t valid_h_end;
    uint32_t ext_offset;
    uint32_t ext_count;
    uint32_t sqe_offset;
    uint16_t sqe_count;
} NakUi;

void nak_render(NakFrameContext *frame);

__attribute__((weak)) uint32_t nak_frame_gen;
__attribute__((weak)) uint32_t nak_heap_used;
__attribute__((weak)) uint32_t nak_ext_table[NAK_EXT_WORDS];
__attribute__((weak)) NakSqe nak_sqe_list[NAK_SQE_CAP];

NAK_MEMORY void *memset(void *dest, int value, size_t len) {
    unsigned char *bytes = (unsigned char *)dest;
    while (len > 0 && ((uintptr_t)bytes & 3u) != 0) {
        *bytes++ = (unsigned char)value;
        len--;
    }
    NakWord word = (uint32_t)(unsigned char)value * 0x01010101u;
    NakWord *words = (NakWord *)(void *)bytes;
    for (; len >= 4; len -= 4) {
        *words++ = word;
    }
    bytes = (unsigned char *)words;
    while (len > 0) {
        *bytes++ = (unsigned char)value;
        len--;
    }
    return dest;
}

NAK_MEMORY void *memcpy(void *dest, const void *src, size_t len) {
    unsigned char *to = (unsigned char *)dest;
    const unsigned char *from = (const unsigned char *)src;
    if ((((uintptr_t)to ^ (uintptr_t)from) & 3u) == 0) {
        while (len > 0 && ((uintptr_t)to & 3u) != 0) {
            *to++ = *from++;
            len--;
        }
        NakWord *to_words = (NakWord *)(void *)to;
        const NakWord *from_words = (const NakWord *)(const void *)from;
        for (; len >= 4; len -= 4) {
            *to_words++ = *from_words++;
        }
        to = (unsigned char *)to_words;
        from = (const unsigned char *)from_words;
    }
    while (len > 0) {
        *to++ = *from++;
        len--;
    }
    return dest;
}

NAK_MEMORY void *memmove(void *dest, const void *src, size_t len) {
    unsigned char *to = (unsigned char *)dest;
    const unsigned char *from = (const unsigned char *)src;
    if (to <= from || to >= from + len) {
        return memcpy(dest, src, len);
    }
    while (len > 0) {
        len--;
        to[len] = from[len];
    }
    return dest;
}

static inline uint32_t nak_address(const void *pointer) {
    return (uint32_t)(uintptr_t)pointer;
}

static inline uint32_t nak_strlen(const char *text) {
    uint32_t len = 0;
    while (text[len] != '\0') {
        len++;
    }
    return len;
}

static inline uint64_t nak_hash_fnv1a_64(uint64_t hash, const unsigned char *bytes, uint32_t len) {
    for (uint32_t at = 0; at < len; at++) {
        hash ^= bytes[at];
        hash *= 0x00000100000001B3ull;
    }
    return hash;
}

static inline uint64_t nak_id(const char *name) {
    uint64_t hash = nak_hash_fnv1a_64(0xCBF29CE484222325ull, (const unsigned char *)name, nak_strlen(name));
    hash &= NAK_ID_PLAIN_MASK;
    return hash == 0 ? 1 : hash;
}

static inline uint64_t nak_item_id(const char *name, uint32_t index) {
    uint64_t hash = nak_hash_fnv1a_64(0xCBF29CE484222325ull, (const unsigned char *)name, nak_strlen(name));
    uint32_t tag = ((uint32_t)(hash >> 32) ^ (uint32_t)hash) & 0x7FFFFFFFu;
    if (tag == 0x7FFFFFFFu) {
        tag--;
    }
    return (uint64_t)(tag | 0x80000000u) << 32 | index;
}

static inline uint64_t nak_child_id(uint64_t parent_id, uint64_t part_id) {
    unsigned char bytes[8];
    for (uint32_t at = 0; at < 8; at++) {
        bytes[at] = (unsigned char)(part_id >> (8 * at));
    }
    uint64_t hash = nak_hash_fnv1a_64(parent_id, bytes, 8) & NAK_ID_PLAIN_MASK;
    return hash == 0 ? 1 : hash;
}

static inline void nak_ui_begin(NakUi *ui, NakFrameContext *frame) {
    nak_frame_gen = nak_frame_gen + 1 == 0 ? 2 : nak_frame_gen + 1;
    NakUi fresh = {0};
    *ui = fresh;
    ui->frame = frame;
    ui->low = frame->frame_arena_offset + NAK_FRAME_ELEMENTS_OFFSET;
    ui->high = frame->frame_arena_offset + frame->frame_arena_size - frame->host_input_bytes;
}

static inline bool nak_ui_is_first_frame(const NakUi *ui) {
    (void)ui;
    return nak_frame_gen == 1;
}

static inline void nak_ui_end(NakUi *ui) {
    NakFrameContext *frame = ui->frame;
    uint32_t input_base = frame->frame_arena_offset + frame->frame_arena_size - frame->host_input_bytes;
    frame->output_flags = ui->output_flags | (ui->overflow ? NAK_FRAME_OUTPUT_ARENA_OVERFLOW : 0u);
    frame->element_count = ui->element_count;
    frame->frame_bytes_used = input_base - ui->high;
    frame->ext_offset = ui->ext_offset;
    frame->ext_count = ui->ext_count;
    frame->sqe_offset = ui->sqe_offset;
    frame->sqe_count = ui->sqe_count;
    frame->redraw_at_us = ui->redraw_at_us;
    frame->wake_at_us = ui->wake_at_us;
    frame->requested_focus_id = ui->requested_focus_id;
    frame->title_offset = ui->title_offset;
    frame->title_len = ui->title_len;
    frame->valid_w_min = ui->valid_w_min;
    frame->valid_w_end = ui->valid_w_end;
    frame->valid_h_min = ui->valid_h_min;
    frame->valid_h_end = ui->valid_h_end;
}

static inline void nak_store_element(uint32_t address, const NakUiElement *element) {
    NakWord *slot = (NakWord *)(uintptr_t)address;
    const NakWord *words = (const NakWord *)(const void *)element;
    __asm__("" : "+r"(slot));
    slot[0] = words[0];
    slot[1] = words[1];
    slot[2] = words[2];
    slot[3] = words[3];
    slot[4] = words[4];
    slot[5] = words[5];
    slot[6] = words[6];
    slot[7] = words[7];
    slot[8] = words[8];
    slot[9] = words[9];
    slot[10] = words[10];
    slot[11] = words[11];
    slot[12] = words[12];
    slot[13] = words[13];
    slot[14] = words[14];
    slot[15] = words[15];
}

static inline uint32_t nak_ui_add(NakUi *ui, NakUiElement element) {
    if (ui->depth > NAK_UI_DEPTH || ui->high - ui->low < sizeof(NakUiElement)) {
        ui->overflow = true;
        return UINT32_MAX;
    }
    element.parent_index = ui->depth == 0 ? UINT32_MAX : ui->parents[ui->depth - 1];
    nak_store_element(ui->low, &element);
    ui->low += sizeof(NakUiElement);
    return ui->element_count++;
}

static inline void nak_ui_open(NakUi *ui, NakUiElement element) {
    uint32_t index = nak_ui_add(ui, element);
    if (ui->depth < NAK_UI_DEPTH) {
        ui->parents[ui->depth] = index;
    } else {
        ui->overflow = true;
    }
    ui->depth++;
}

static inline void nak_ui_close(NakUi *ui) {
    if (ui->depth > 0) {
        ui->depth--;
    }
}

static inline uint32_t nak_ui_write_down(NakUi *ui, const void *bytes, uint32_t len) {
    uint32_t free_bytes = ui->high - ui->low;
    if (free_bytes < sizeof(NakUiElement) || free_bytes - sizeof(NakUiElement) < len) {
        ui->overflow = true;
        return 0;
    }
    ui->high -= len;
    memmove((void *)(uintptr_t)ui->high, bytes, len);
    return ui->high;
}

static inline void nak_ui_text_static_n(NakUi *ui, NakUiElement element, const char *text, uint32_t len) {
    element.text_offset = nak_address(text);
    element.text_len = len;
    nak_ui_add(ui, element);
}

static inline void nak_ui_text_static(NakUi *ui, NakUiElement element, const char *text) {
    nak_ui_text_static_n(ui, element, text, nak_strlen(text));
}

static inline void nak_ui_text_n(NakUi *ui, NakUiElement element, const char *text, uint32_t len) {
    if (len == 0) {
        nak_ui_text_static_n(ui, element, text, 0);
        return;
    }
    uint32_t offset = nak_ui_write_down(ui, text, len);
    if (offset != 0) {
        nak_ui_text_static_n(ui, element, (const char *)(uintptr_t)offset, len);
    }
}

static inline void nak_ui_text(NakUi *ui, NakUiElement element, const char *text) {
    nak_ui_text_n(ui, element, text, nak_strlen(text));
}

static inline void nak_ui_text_u32(NakUi *ui, NakUiElement element, uint32_t value) {
    char digits[10];
    uint32_t at = sizeof(digits);
    do {
        digits[--at] = (char)('0' + value % 10);
        value /= 10;
    } while (value != 0);
    nak_ui_text_n(ui, element, digits + at, sizeof(digits) - at);
}

static inline const char *nak_route(const NakFrameContext *frame, uint32_t *len) {
    *len = frame->route_len;
    return (const char *)(uintptr_t)frame->route_offset;
}

static inline uint32_t nak_ui_write_ext(NakUi *ui, const uint32_t *words, uint32_t count) {
    if (count == 0) {
        return 0;
    }
    if (NAK_EXT_WORDS - ui->ext_count < count) {
        ui->overflow = true;
        return 0;
    }
    for (uint32_t at = 0; at < count; at++) {
        nak_ext_table[ui->ext_count + at] = words[at];
    }
    uint32_t ext_index = ui->ext_count + 1;
    ui->ext_offset = nak_address(nak_ext_table);
    ui->ext_count += count;
    return ext_index;
}

static inline uint32_t nak_ui_write_bg_paint(NakUi *ui, uint32_t hover_bg, uint32_t active_bg) {
    uint32_t record[9] = {
        NAK_EXT_HOVER_PAINT | NAK_EXT_ACTIVE_PAINT | NAK_EXT_PAINT_BG << NAK_EXT_HOVER_FIELDS_SHIFT |
            NAK_EXT_PAINT_BG << NAK_EXT_ACTIVE_FIELDS_SHIFT,
        hover_bg, 0, 0, 0, active_bg, 0, 0, 0,
    };
    return nak_ui_write_ext(ui, record, 9);
}

static inline uint32_t nak_with_alpha(uint32_t rgba, uint8_t alpha) {
    return (rgba & 0xFFFFFF00u) | alpha;
}

static inline void nak_ui_button(NakUi *ui, uint64_t id, const char *label) {
    NakUiElement element = {
        .id = id,
        .layout_flags = NAK_MAIN(NAK_ALIGN_CENTER) | NAK_CROSS(NAK_ALIGN_CENTER) | NAK_LAYOUT_NO_SELECT,
        .height = 28,
        .padding = {0, 12, 0, 12},
        .font_size = 14,
        .corner_radius = 6,
        .role = NAK_ROLE_BUTTON,
    };
    if (id == NAK_DISABLED_ID) {
        if (ui->disabled_cursor == 0) {
            uint32_t record[1] = {(uint32_t)NAK_CURSOR_NOT_ALLOWED << NAK_EXT_CURSOR_SHIFT};
            ui->disabled_cursor = nak_ui_write_ext(ui, record, 1);
        }
        element.bg_color = nak_with_alpha(NAK_PALETTE_MOCHA_PRIMARY, 0x60);
        element.text_color = nak_with_alpha(NAK_PALETTE_MOCHA_ON_PRIMARY, 0x60);
        element.ext_index = ui->disabled_cursor;
    } else {
        if (ui->button_paint == 0) {
            ui->button_paint =
                nak_ui_write_bg_paint(ui, NAK_PALETTE_MOCHA_PRIMARY_HOVER, NAK_PALETTE_MOCHA_PRIMARY_ACTIVE);
        }
        element.bg_color = NAK_PALETTE_MOCHA_PRIMARY;
        element.text_color = NAK_PALETTE_MOCHA_ON_PRIMARY;
        element.ext_index = ui->button_paint;
        element.a11y_flags = id == 0 ? 0 : NAK_A11Y_TAKES_POINTER;
    }
    nak_ui_text(ui, element, label);
}

static inline void *nak_heap_alloc(const NakUi *ui, uint32_t size, uint32_t align) {
    if (align == 0 || (align & (align - 1)) != 0) {
        return NULL;
    }
    uint32_t base = ui->frame->heap_offset;
    uint32_t start = (base + nak_heap_used + align - 1) & ~(align - 1);
    if (start < base || start - base > ui->frame->heap_size || ui->frame->heap_size - (start - base) < size) {
        return NULL;
    }
    nak_heap_used = start - base + size;
    return (void *)(uintptr_t)start;
}

static inline bool nak_log(NakUi *ui, uint16_t op, const char *text, uint32_t len) {
    if (len == 0 || ui->sqe_count >= NAK_SQE_CAP || len > NAK_MAX_LOG_BYTES) {
        return false;
    }
    uint32_t offset = nak_ui_write_down(ui, text, len);
    if (offset == 0) {
        return false;
    }
    NakSqe sqe = {.op = op, .path_offset = offset, .path_len = len};
    nak_sqe_list[ui->sqe_count] = sqe;
    ui->sqe_count++;
    ui->sqe_offset = nak_address(nak_sqe_list);
    return true;
}

static inline bool nak_log_info(NakUi *ui, const char *text) {
    return nak_log(ui, NAK_OP_LOG_INFO, text, nak_strlen(text));
}

static inline bool nak_log_warn(NakUi *ui, const char *text) {
    return nak_log(ui, NAK_OP_LOG_WARNING, text, nak_strlen(text));
}

static inline bool nak_log_error(NakUi *ui, const char *text) {
    return nak_log(ui, NAK_OP_LOG_ERROR, text, nak_strlen(text));
}

__attribute__((noreturn)) static inline void nak_trap(void) {
    __asm__ volatile("unimp");
    __builtin_unreachable();
}

#endif
