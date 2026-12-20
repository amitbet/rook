//! A browser key, by its `KeyboardEvent.code` (the physical key, whatever
//! the layout types), as Roblox's `Enum.KeyCode` names it. The same table
//! as rook-client's winit keys: the DOM's code names are the ones winit's
//! `KeyCode` copies.

/// The `Enum.KeyCode` item for a `KeyboardEvent.code`; `None` for keys
/// Roblox has no code for.
pub fn roblox_key(code: &str) -> Option<&'static str> {
    if let Some(letter) = code.strip_prefix("Key") {
        return LETTERS.iter().copied().find(|l| *l == letter);
    }
    Some(match code {
        "Digit0" => "Zero",
        "Digit1" => "One",
        "Digit2" => "Two",
        "Digit3" => "Three",
        "Digit4" => "Four",
        "Digit5" => "Five",
        "Digit6" => "Six",
        "Digit7" => "Seven",
        "Digit8" => "Eight",
        "Digit9" => "Nine",
        "Space" => "Space",
        "Enter" => "Return",
        "Escape" => "Escape",
        "Backspace" => "Backspace",
        "Tab" => "Tab",
        "ShiftLeft" => "LeftShift",
        "ShiftRight" => "RightShift",
        "ControlLeft" => "LeftControl",
        "ControlRight" => "RightControl",
        "AltLeft" => "LeftAlt",
        "AltRight" => "RightAlt",
        "MetaLeft" => "LeftSuper",
        "MetaRight" => "RightSuper",
        "CapsLock" => "CapsLock",
        "ArrowUp" => "Up",
        "ArrowDown" => "Down",
        "ArrowLeft" => "Left",
        "ArrowRight" => "Right",
        "Insert" => "Insert",
        "Delete" => "Delete",
        "Home" => "Home",
        "End" => "End",
        "PageUp" => "PageUp",
        "PageDown" => "PageDown",
        "Minus" => "Minus",
        "Equal" => "Equals",
        "BracketLeft" => "LeftBracket",
        "BracketRight" => "RightBracket",
        "Backslash" => "BackSlash",
        "Semicolon" => "Semicolon",
        "Quote" => "Quote",
        "Comma" => "Comma",
        "Period" => "Period",
        "Slash" => "Slash",
        "Backquote" => "Backquote",
        "F1" => "F1",
        "F2" => "F2",
        "F3" => "F3",
        "F4" => "F4",
        "F5" => "F5",
        "F6" => "F6",
        "F7" => "F7",
        "F8" => "F8",
        "F9" => "F9",
        "F10" => "F10",
        "F11" => "F11",
        "F12" => "F12",
        "Numpad0" => "KeypadZero",
        "Numpad1" => "KeypadOne",
        "Numpad2" => "KeypadTwo",
        "Numpad3" => "KeypadThree",
        "Numpad4" => "KeypadFour",
        "Numpad5" => "KeypadFive",
        "Numpad6" => "KeypadSix",
        "Numpad7" => "KeypadSeven",
        "Numpad8" => "KeypadEight",
        "Numpad9" => "KeypadNine",
        "NumpadEnter" => "KeypadEnter",
        "NumpadAdd" => "KeypadPlus",
        "NumpadSubtract" => "KeypadMinus",
        "NumpadMultiply" => "KeypadMultiply",
        "NumpadDivide" => "KeypadDivide",
        "NumpadDecimal" => "KeypadPeriod",
        _ => return None,
    })
}

const LETTERS: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];

#[cfg(test)]
mod tests {
    use super::roblox_key;

    #[test]
    fn names_exist_in_the_key_code_enum() {
        let e = rook_reflection::database()
            .enum_by_name("KeyCode")
            .expect("KeyCode");
        for code in [
            "KeyA",
            "KeyW",
            "KeyZ",
            "Digit7",
            "Space",
            "Enter",
            "ShiftLeft",
            "MetaRight",
            "ArrowUp",
            "Equal",
            "Backslash",
            "Backquote",
            "F12",
            "Numpad5",
            "NumpadDecimal",
        ] {
            let name = roblox_key(code).expect(code);
            assert!(e.items.iter().any(|(n, _)| *n == name), "{code} -> {name}");
        }
        assert_eq!(roblox_key("KeyAB"), None);
        assert_eq!(roblox_key("IntlRo"), None);
    }
}
