use base::{
    message_proto::{key_event, ControlKey, KeyEvent, MouseEvent},
    session_protocol::input::*,
};
use std::num::NonZeroU8;
use xscc_moonlight_client::{
    Connection, InputError, InputEvent, KeyModifiers, PointerButton, ScrollAxis,
};

pub(super) fn pointer(
    connection: &mut Connection,
    event: &MouseEvent,
    extent: (u32, u32),
) -> Result<(), InputError> {
    let kind = event.mask & MOUSE_TYPE_MASK;
    match kind {
        MOUSE_TYPE_MOVE => {
            let (Ok(x), Ok(y), Ok(width), Ok(height)) = (
                event.x.try_into(),
                event.y.try_into(),
                extent.0.try_into(),
                extent.1.try_into(),
            ) else {
                return Err(InputError::InvalidPointerPosition);
            };
            connection.send_input(InputEvent::PointerPosition {
                x,
                y,
                width,
                height,
            })
        }
        MOUSE_TYPE_MOVE_RELATIVE => connection.send_input(InputEvent::PointerMove {
            delta_x: short(event.x),
            delta_y: short(event.y),
        }),
        MOUSE_TYPE_DOWN | MOUSE_TYPE_UP => {
            let button = match event.mask >> 3 {
                MOUSE_BUTTON_LEFT => PointerButton::Left,
                MOUSE_BUTTON_RIGHT => PointerButton::Right,
                MOUSE_BUTTON_WHEEL => PointerButton::Middle,
                MOUSE_BUTTON_BACK => PointerButton::Back,
                MOUSE_BUTTON_FORWARD => PointerButton::Forward,
                _ => return Ok(()),
            };
            connection.send_input(InputEvent::PointerButton {
                button,
                pressed: kind == MOUSE_TYPE_DOWN,
            })
        }
        MOUSE_TYPE_WHEEL | MOUSE_TYPE_TRACKPAD => {
            let units = if kind == MOUSE_TYPE_WHEEL { 120 } else { 1 };
            for (axis, delta) in [
                (ScrollAxis::Horizontal, event.x.saturating_neg()),
                (ScrollAxis::Vertical, event.y),
            ] {
                if delta != 0 {
                    connection.send_input(InputEvent::Scroll {
                        axis,
                        units: short(delta.saturating_mul(units)),
                    })?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub(super) fn key(connection: &mut Connection, event: &KeyEvent) -> Result<(), InputError> {
    let mut modifiers = KeyModifiers::default();
    for key in &event.modifiers {
        match key.enum_value() {
            Ok(ControlKey::Shift | ControlKey::RShift) => modifiers.shift = true,
            Ok(ControlKey::Control | ControlKey::RControl) => modifiers.control = true,
            Ok(ControlKey::Alt | ControlKey::RAlt | ControlKey::Option) => modifiers.alt = true,
            Ok(ControlKey::Meta | ControlKey::RWin) => modifiers.meta = true,
            _ => {}
        }
    }

    let code = match &event.union {
        Some(key_event::Union::ControlKey(value)) => {
            match value.enum_value().ok().and_then(virtual_key) {
                Some((code, extended)) => {
                    modifiers.extended = extended;
                    code
                }
                None => return Ok(()),
            }
        }
        Some(key_event::Union::Chr(value)) => {
            let Some(character) = char::from_u32(*value) else {
                return Ok(());
            };
            if let Some((code, shift)) = ascii_key(character) {
                modifiers.shift |= shift;
                code
            } else if event.down || event.press {
                return connection.send_text(character.encode_utf8(&mut [0; 4]));
            } else {
                return Ok(());
            }
        }
        Some(key_event::Union::Unicode(value)) => {
            return match char::from_u32(*value) {
                Some(character) => connection.send_text(character.encode_utf8(&mut [0; 4])),
                None => Ok(()),
            };
        }
        Some(key_event::Union::Seq(text)) => return connection.send_text(text),
        _ => return Ok(()),
    };
    let virtual_key = NonZeroU8::new(code).expect("invariant: mapped virtual keys are positive");
    if event.press {
        connection.send_input(InputEvent::Key {
            virtual_key,
            pressed: true,
            modifiers,
        })?;
    }
    connection.send_input(InputEvent::Key {
        virtual_key,
        pressed: event.down && !event.press,
        modifiers,
    })
}

fn short(value: i32) -> i16 {
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn virtual_key(key: ControlKey) -> Option<(u8, bool)> {
    use ControlKey::*;
    let code = match key {
        Backspace => 0x08,
        Tab => 0x09,
        Return | NumpadEnter => 0x0d,
        Pause => 0x13,
        CapsLock => 0x14,
        Escape => 0x1b,
        Space => 0x20,
        PageUp => 0x21,
        PageDown => 0x22,
        End => 0x23,
        Home => 0x24,
        LeftArrow => 0x25,
        UpArrow => 0x26,
        RightArrow => 0x27,
        DownArrow => 0x28,
        Snapshot => 0x2c,
        Insert => 0x2d,
        Delete => 0x2e,
        Meta => 0x5b,
        RWin => 0x5c,
        Apps => 0x5d,
        Numpad0 => 0x60,
        Numpad1 => 0x61,
        Numpad2 => 0x62,
        Numpad3 => 0x63,
        Numpad4 => 0x64,
        Numpad5 => 0x65,
        Numpad6 => 0x66,
        Numpad7 => 0x67,
        Numpad8 => 0x68,
        Numpad9 => 0x69,
        Multiply => 0x6a,
        Add => 0x6b,
        Separator => 0x6c,
        Subtract => 0x6d,
        Decimal => 0x6e,
        Divide => 0x6f,
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7a,
        F12 => 0x7b,
        NumLock => 0x90,
        Scroll => 0x91,
        Shift => 0xa0,
        RShift => 0xa1,
        Control => 0xa2,
        RControl => 0xa3,
        Alt | Option => 0xa4,
        RAlt => 0xa5,
        VolumeMute => 0xad,
        VolumeDown => 0xae,
        VolumeUp => 0xaf,
        _ => return None,
    };
    Some((
        code,
        matches!(
            key,
            NumpadEnter
                | PageUp
                | PageDown
                | End
                | Home
                | LeftArrow
                | UpArrow
                | RightArrow
                | DownArrow
                | Snapshot
                | Insert
                | Delete
                | Meta
                | RWin
                | Apps
                | Divide
                | RControl
                | RAlt
        ),
    ))
}

fn ascii_key(character: char) -> Option<(u8, bool)> {
    if character.is_ascii_alphanumeric() {
        return Some((
            character.to_ascii_uppercase() as u8,
            character.is_ascii_uppercase(),
        ));
    }
    // US Win32 virtual-key layout used by the Moonlight keyboard API.
    let code = match character {
        ' ' => return Some((0x20, false)),
        ';' | ':' => 0xba,
        '=' | '+' => 0xbb,
        ',' | '<' => 0xbc,
        '-' | '_' => 0xbd,
        '.' | '>' => 0xbe,
        '/' | '?' => 0xbf,
        '`' | '~' => 0xc0,
        '[' | '{' => 0xdb,
        '\\' | '|' => 0xdc,
        ']' | '}' => 0xdd,
        '\'' | '"' => 0xde,
        value => {
            return "!@#$%^&*()"
                .chars()
                .position(|c| c == value)
                .map(|index| (b'0' + ((index + 1) % 10) as u8, true))
        }
    };
    Some((code, ":+<_>?~{|}\"".contains(character)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_keyboard_punctuation_and_extended_navigation() {
        assert_eq!(ascii_key('a'), Some((b'A', false)));
        assert_eq!(ascii_key('A'), Some((b'A', true)));
        assert_eq!(ascii_key('?'), Some((0xbf, true)));
        assert_eq!(ascii_key(')'), Some((b'0', true)));
        assert_eq!(ascii_key('你'), None);
        assert_eq!(virtual_key(ControlKey::LeftArrow), Some((0x25, true)));
        assert_eq!(virtual_key(ControlKey::F12), Some((0x7b, false)));
    }
}
