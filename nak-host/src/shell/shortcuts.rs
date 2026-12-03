//! The shortcuts of the shell, the keys that run an action of the window bar or of a View bar, which the keys and the
//! tooltips of the buttons read from one table.
#![forbid(unsafe_code)]

use winit::event::KeyEvent;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};

const ANY: Chord = Chord {
    control: None,
    alt: None,
    shift: None,
};
const CONTROL: Chord = Chord {
    control: Some(true),
    alt: Some(false),
    shift: None,
};
const CONTROL_SHIFT: Chord = Chord {
    shift: Some(true),
    ..CONTROL
};
const CONTROL_ALONE: Chord = Chord {
    shift: Some(false),
    ..CONTROL
};
const ALT: Chord = Chord {
    control: Some(false),
    alt: Some(true),
    shift: None,
};
const ALT_ALONE: Chord = Chord {
    shift: Some(false),
    ..ALT
};
const ALT_SHIFT: Chord = Chord {
    shift: Some(true),
    ..ALT
};
// @INVARIANT The first row that matches a key wins, so a row with Shift comes before the same key with either
#[rustfmt::skip]
const SHORTCUTS: [Shortcut; 21] = [
    shortcut(ANY,            ShortcutKey::Named(NamedKey::F5),         ShellAction::Reload,                           "F5"),
    shortcut(ANY,            ShortcutKey::Named(NamedKey::F12),        ShellAction::DevTools,                         "F12"),
    shortcut(CONTROL_SHIFT,  ShortcutKey::Named(NamedKey::Tab),        ShellAction::CycleTab { is_backward: true },   "Ctrl+Shift+Tab"),
    shortcut(CONTROL_ALONE,  ShortcutKey::Named(NamedKey::Tab),        ShellAction::CycleTab { is_backward: false },  "Ctrl+Tab"),
    shortcut(ALT_SHIFT,      ShortcutKey::Named(NamedKey::Enter),      ShellAction::OpenInNewView,                    "Alt+Shift+Enter"),
    shortcut(ALT,            ShortcutKey::Named(NamedKey::Enter),      ShellAction::OpenInNewTab,                     "Alt+Enter"),
    shortcut(ALT_SHIFT,      ShortcutKey::Code(KeyCode::Backslash),    ShellAction::PreviousSplit,                    "Alt+Shift+\\"),
    shortcut(ALT,            ShortcutKey::Code(KeyCode::Backslash),    ShellAction::Split,                            "Alt+\\"),
    shortcut(ALT_ALONE,      ShortcutKey::Named(NamedKey::ArrowLeft),  ShellAction::Back,                             "Alt+Left"),
    shortcut(ALT_ALONE,      ShortcutKey::Named(NamedKey::ArrowRight), ShellAction::Forward,                          "Alt+Right"),
    shortcut(ALT,            ShortcutKey::Code(KeyCode::Digit1),       ShellAction::SelectView(0),                    "Alt+1"),
    shortcut(ALT,            ShortcutKey::Code(KeyCode::Digit2),       ShellAction::SelectView(1),                    "Alt+2"),
    shortcut(ALT,            ShortcutKey::Code(KeyCode::Digit3),       ShellAction::SelectView(2),                    "Alt+3"),
    shortcut(ALT,            ShortcutKey::Code(KeyCode::Digit4),       ShellAction::SelectView(3),                    "Alt+4"),
    shortcut(CONTROL,        ShortcutKey::Code(KeyCode::Backslash),    ShellAction::NewView,                          "Ctrl+\\"),
    shortcut(CONTROL,        ShortcutKey::Code(KeyCode::Comma),        ShellAction::CycleView { is_backward: true },  "Ctrl+,"),
    shortcut(CONTROL,        ShortcutKey::Code(KeyCode::Period),       ShellAction::CycleView { is_backward: false }, "Ctrl+."),
    shortcut(CONTROL,        ShortcutKey::Letter("t", KeyCode::KeyT),  ShellAction::NewTab,                           "Ctrl+T"),
    shortcut(CONTROL_SHIFT,  ShortcutKey::Letter("w", KeyCode::KeyW),  ShellAction::CloseTab,                         "Ctrl+Shift+W"),
    shortcut(CONTROL,        ShortcutKey::Letter("w", KeyCode::KeyW),  ShellAction::CloseView,                        "Ctrl+W"),
    shortcut(CONTROL,        ShortcutKey::Letter("l", KeyCode::KeyL),  ShellAction::FocusAddress,                     "Ctrl+L"),
];
// Ctrl+R reloads too, after F5, so the label of a reload stays F5
const SECOND_RELOAD: Shortcut = shortcut(
    CONTROL,
    ShortcutKey::Letter("r", KeyCode::KeyR),
    ShellAction::Reload,
    "Ctrl+R",
);

/// The actions a shortcut runs. A tab, a View and a split take their ids from the state of the shell.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum ShellAction {
    Back,
    Forward,
    Reload,
    DevTools,
    CycleTab { is_backward: bool },
    OpenInNewTab,
    OpenInNewView,
    Split,
    PreviousSplit,
    SelectView(u32),
    NewView,
    CycleView { is_backward: bool },
    NewTab,
    CloseTab,
    CloseView,
    FocusAddress,
}

/// The action of the first shortcut that `event` with `modifiers` matches.
pub(super) fn find_shortcut_action(
    event: &KeyEvent,
    modifiers: ModifiersState,
) -> Option<ShellAction> {
    (SHORTCUTS.iter())
        .chain([&SECOND_RELOAD])
        .find(|shortcut| shortcut.chord.matches(modifiers) && shortcut.key.matches(event))
        .map(|shortcut| shortcut.action)
}

/// The keys of the first shortcut that runs `action`, as a tooltip names them.
pub(super) fn find_shortcut_label(action: ShellAction) -> Option<&'static str> {
    (SHORTCUTS.iter())
        .find(|shortcut| shortcut.action == action)
        .map(|shortcut| shortcut.label)
}

/// A shortcut letter matches the logical key while the layout types ASCII and the physical key only on a layout such as
/// Greek, because KeyCode KeyW sits on the Z of AZERTY.
pub(super) fn is_letter_key(event: &KeyEvent, letter: &str, code: KeyCode) -> bool {
    match &event.logical_key {
        Key::Character(text) if text.is_ascii() => text.eq_ignore_ascii_case(letter),
        _ => event.physical_key == PhysicalKey::Code(code),
    }
}

#[derive(Copy, Clone)]
enum ShortcutKey {
    Named(NamedKey),
    Code(KeyCode),
    Letter(&'static str, KeyCode),
}

impl ShortcutKey {
    fn matches(self, event: &KeyEvent) -> bool {
        match self {
            Self::Named(named) => event.logical_key == Key::Named(named),
            Self::Code(code) => event.physical_key == PhysicalKey::Code(code),
            Self::Letter(letter, code) => is_letter_key(event, letter, code),
        }
    }
}

// The modifiers of a shortcut, each held, let go or either
#[derive(Copy, Clone)]
struct Chord {
    control: Option<bool>,
    alt: Option<bool>,
    shift: Option<bool>,
}

impl Chord {
    fn matches(self, modifiers: ModifiersState) -> bool {
        let fits = |wanted: Option<bool>, held: bool| wanted.is_none_or(|wanted| wanted == held);
        fits(self.control, modifiers.control_key())
            && fits(self.alt, modifiers.alt_key())
            && fits(self.shift, modifiers.shift_key())
    }
}

struct Shortcut {
    chord: Chord,
    key: ShortcutKey,
    action: ShellAction,
    label: &'static str,
}

const fn shortcut(
    chord: Chord,
    key: ShortcutKey,
    action: ShellAction,
    label: &'static str,
) -> Shortcut {
    Shortcut {
        chord,
        key,
        action,
        label,
    }
}
