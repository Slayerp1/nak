## Unreleased

### Added

- Built-in Markdown viewer for `.md` and `.markdown` files with HTML tags, tables, sticky table headers, headings, links, inline pictures, and automatic refresh when files on disk change (`nak` also appears under Open with on Windows and Linux)
- Folders of Markdown pages open in the viewer with a `SUMMARY.md` or generated sidebar menu (collapsing into a sticky drawer on narrow windows), and folder catalogs list both apps and documents
- `nak-pack pack` turns Markdown pages and their linked assets into signed single-file sites, and `nakd` serves apps of a newer ABI so clients can tell when a newer `nak` is required
- Paragraphs with inline links, bold, code, pictures, headings, page roles (`ui.heading`, `ui.table`, `ui.header_row`, `ui.aligned_rows`, `Style::role`, `Style::expanded`, `Style::selected`, `Style::keeps_scroll`), and physical horizontal alignment (`align_left`, `align_right`)
- Form field labels and states: `ui.label_for`, disabled text fields with `DISABLED_ID`, read-only fields (`.read_only()`), and invalid field and select styling (`.invalid(...)`)
- Right click and context menus for apps (`.takes_right_click()`, `ui.context_menu`, `frame.right_clicked_id()`, `frame.right_pressed_id()`, `frame.is_context_menu_open(id)`, `Shift+F10`, and `Menu`), plus built-in right-click menus for `nak` pages, the address bar, and tabs (`Ctrl+T` opens a tab beside the active one)
- Themes for `nak` (`Slate`, `Mocha`, `Gray`, `Ember` and `Light`) under Appearance in Settings, custom `<data folder>/themes/<id>.theme` files, and `frame.uses_dark_mode()`, `frame.uses_high_contrast()`, and `frame.uses_reduced_motion()` on every frame
- Host-owned color picker (`ui.color_picker(id, &mut color)` with optional `.alpha()`, `PickedColor`, and `ColorInput`) with a saturation-value square, hue strip, optional alpha strip, swatch, and hex field
- `mines` example full-stack game with server-tracked best times and right-click flagging, with a card beside `DOOM` on the home page
- `http://` links open in the system browser after showing the unencrypted scheme in the link preview
- `Query::take_changed` for reacting to refreshed responses even when the payload length stays the same
- `nak --screenshot` accepts `--with-bars` to include the tab bar and address bar, and `--theme <id>` to pick the theme
- `Gray Steel`, `Gray Teal`, and `Gray Amber` variations of the `Gray` theme, picked with the dots on the `Gray` card, and a `scrollbar` color in themes and theme files for the scrollbar thumb of `nak` pages
- `TOGGLE_KNOB_SIZE` in `nak-ui`, the size of the knob of `ui.toggle`
- Theme editor preview highlights the colors used by the hovered part (and the parts using a hovered color row), with a button, switch, and list row shown at rest, hovered, and pressed
- Contrast warnings in the theme editor and Settings for colors below WCAG 2 minimum contrast
- `Style::selects_on_focus` (`A11Y_SELECTS_ON_FOCUS`) to select all text in a field on the press that focuses it, used by the hex field of `ui.color_picker`
- `Ctrl+Z` and `Ctrl+Y` (`Ctrl+Shift+Z`) in the theme editor step back and forward through the last 60 color changes, mode switches, saves, and card presses
- `Overwrite <name>` in the theme editor writes a draft over the theme file it started from, and a `Save` whose name matches an existing theme file asks first, in a dialog that `Esc` or a click outside cancels
- The theme editor highlights each element of the preview on its own, starts the name of a new theme as `<theme> copy`, enables `Save` only after a change, and shows the theme under edit on the window only while its tab is in front
- Theme editor drafts saved to `<data folder>/drafts/` across restarts as `<name> · Draft *` cards until saved or deleted with `x`
- Theme editor at `about:themes` (opened from Appearance in Settings) with a color list, a color picker, a live preview pane, the theme under edit shown on the whole window, `Save` to `<data folder>/themes/<id>.theme`, and `Copy` of the file text or a Rust `const` `Palette`

### Changed

- A disabled `Variant::Primary` button takes the faded colors of a disabled `Variant::Secondary`, so its label reads on its fill

- `ABI_VERSION` bumped to 2 (v0.1.0 apps continue to run), and every render now runs under the same 160 M instruction limit (hot-frame throttling counts 3 consecutive frames above 31.5 M instructions within 1 second of each other)
- `ui.slider(id, &mut permille)` and `ui.slider_steps(id, &mut index, &values)` are now owned by the Host, and `frame.find_changed_value(id)` with `EVENT_VALUE_CHANGED` replaces `frame.update_slider`, `frame.update_slider_steps` and the four `slider_*_from_*` helpers
- `nak_ui::TextInputBuffer` adds two required methods, `as_str` and `set`, so external implementors must add them
- App palettes are now named `Palette` with a separate `accent` and `accent_hover` color for links, `Tone::Info`, and focus rings, and the built-in palettes `GRAY`, `GRAY_STEEL`, `GRAY_TEAL`, `GRAY_AMBER`, `SLATE`, `MOCHA`, `EMBER` and `LIGHT`
- Shorter `nak-ui` and `nak-sdk` calls. `ui.span` is removed (text directly inside a paragraph flows), `link`, `link_to`, and `style_link` take styles consistently, `style_alt` is removed (image calls take `alt` last), `title_copy` and `read_input_text` are removed in favor of `TextSource`, `frame.committed_text`, and `frame.locale`, and `icon_text`, `option_id`, and `select_list_id` are no longer re-exported from `nak-sdk`
- Pressing a modal backdrop emits `is_dismissed(backdrop)` like `Esc`, `PointerEvent::button` now carries the `POINTER_BUTTON_*` bitmask, and `PointerEvent::x()` and `y()` round down
- A bare `name.md` or `name.markdown` typed in the address bar is refused with instructions to use `./name.md` or `nak://name.md`, and Reload preserves scroll offsets
- Cut-text tooltips now render in the colors of the app
- The border of a choice group (`ui.style_choice_group`) now takes `palette.border`, and `palette.surface_active` stays for pressed and selected fills
- A frame of an app now starts with `Palette::GRAY` in dark mode and `Palette::LIGHT` in light mode, so an app without its own palette turns light under the `Light` theme of `nak`
- Apps rendered by `--screenshot` follow the dark mode of the active `nak` theme, as in a window, so an app without its own palette draws dark under the default `Slate`
- `ui.toggle` draws its off track in a mid gray with the same knob as its on state, and `ui.checkbox` and `ui.radio` draw their off state as a `bg` box with a 1 px mid gray border
- `nak_ui::Ui` takes a lifetime for its palette (`Ui<'p, S>`), and the builders `SliderSteps`, `ColorPicker`, `TextInput`, `Select`, and `ResizeHandle` carry it (`nak_sdk::Ui` and app code are unchanged)

### Fixed

- Words that fit on a line stay on that line when a trailing space overflows, and trailing spaces are trimmed cleanly
- Tabs render as four empty spaces and carriage returns have zero width, and Windows `\r\n` line endings behave as a single line break for layout, caret movement, selection, and copy

## v0.1.0 (2026-12-15)

### Added

- Native desktop client for signed .nak apps, with tabs, split panes and a renderer that draws the whole window in one Vulkan draw call
- Memory-isolated RISC-V sandbox with an x86_64 JIT and an instruction budget per frame
- nak:// networking over QUIC and TCP with publisher key pinning and key rotation
- Built-in Home, Settings, Updates, Shortcuts and Licenses pages, and an F12 DevTools overlay
- Signed in-app updates from GitHub Releases

## v0.0.1 (2026-12-15)

### Added

- Initial signed release build for Windows and Linux to verify the release pipeline and in-app updates ahead of v0.1.0
