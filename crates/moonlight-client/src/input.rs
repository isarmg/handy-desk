use std::{
    error::Error,
    ffi::{c_char, c_int, c_short, c_uint},
    fmt,
    num::NonZeroU8,
};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub meta: bool,
    pub extended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollAxis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    PointerMove {
        delta_x: i16,
        delta_y: i16,
    },
    PointerPosition {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    },
    PointerButton {
        button: PointerButton,
        pressed: bool,
    },
    Key {
        /// Win32 virtual-key code, as required by Limelight's keyboard API.
        virtual_key: NonZeroU8,
        pressed: bool,
        modifiers: KeyModifiers,
    },
    Scroll {
        axis: ScrollAxis,
        /// High-resolution wheel units, with 120 units per click.
        units: i16,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    InvalidPointerPosition,
    TextTooLong,
    Engine(c_int),
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPointerPosition => {
                f.write_str("Moonlight pointer position is outside its reference area")
            }
            Self::TextTooLong => f.write_str("Moonlight text input exceeds the packet limit"),
            Self::Engine(code) => write!(f, "Moonlight could not queue input ({code})"),
        }
    }
}

impl Error for InputError {}

unsafe extern "C" {
    #[link_name = "LiSendMouseMoveEvent"]
    fn move_pointer(delta_x: c_short, delta_y: c_short) -> c_int;
    #[link_name = "LiSendMousePositionEvent"]
    fn position_pointer(x: c_short, y: c_short, width: c_short, height: c_short) -> c_int;
    #[link_name = "LiSendHighResScrollEvent"]
    fn scroll_vertical(units: c_short) -> c_int;
    #[link_name = "LiSendHighResHScrollEvent"]
    fn scroll_horizontal(units: c_short) -> c_int;
    #[link_name = "LiSendUtf8TextEvent"]
    fn send_utf8(text: *const c_char, length: c_uint) -> c_int;
    fn xscc_moonlight_pointer_button(button: u8, pressed: bool) -> c_int;
    fn xscc_moonlight_key(
        virtual_key: u8,
        pressed: bool,
        shift: bool,
        control: bool,
        alt: bool,
        meta: bool,
        extended: bool,
    ) -> c_int;
}

pub(crate) fn send_text(text: &str) -> Result<(), InputError> {
    // Bounds the message enqueued by Limelight, including for pasted text.
    if text.len() > 4096 {
        return Err(InputError::TextTooLong);
    }
    if text.is_empty() {
        return Ok(());
    }
    // Limelight copies exactly the supplied length into its owned input packet.
    match unsafe { send_utf8(text.as_ptr().cast(), text.len() as c_uint) } {
        0 => Ok(()),
        code => Err(InputError::Engine(code)),
    }
}

pub(crate) fn send(input: InputEvent) -> Result<(), InputError> {
    // The worker owns the only connection. Limelight queues these events synchronously.
    let result = unsafe {
        match input {
            InputEvent::PointerMove { delta_x, delta_y } => move_pointer(delta_x, delta_y),
            InputEvent::PointerPosition {
                x,
                y,
                width,
                height,
            } => {
                // Limelight subtracts one from each reference dimension.
                if width < 2
                    || height < 2
                    || x >= width
                    || y >= height
                    || width > i16::MAX as u16
                    || height > i16::MAX as u16
                {
                    return Err(InputError::InvalidPointerPosition);
                }
                position_pointer(x as i16, y as i16, width as i16, height as i16)
            }
            InputEvent::PointerButton { button, pressed } => {
                xscc_moonlight_pointer_button(button as u8, pressed)
            }
            InputEvent::Key {
                virtual_key,
                pressed,
                modifiers,
            } => xscc_moonlight_key(
                virtual_key.get(),
                pressed,
                modifiers.shift,
                modifiers.control,
                modifiers.alt,
                modifiers.meta,
                modifiers.extended,
            ),
            InputEvent::Scroll { axis, units } => match axis {
                ScrollAxis::Vertical => scroll_vertical(units),
                ScrollAxis::Horizontal => scroll_horizontal(units),
            },
        }
    };
    match result {
        0 => Ok(()),
        code => Err(InputError::Engine(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_pointer_rejects_out_of_area_and_unrepresentable_dimensions() {
        for (x, y, width, height) in [
            (0, 0, 0, 2),
            (0, 0, 1, 2),
            (0, 0, 2, 1),
            (2, 0, 2, 2),
            (0, 0, i16::MAX as u16 + 1, 2),
        ] {
            assert_eq!(
                send(InputEvent::PointerPosition {
                    x,
                    y,
                    width,
                    height,
                }),
                Err(InputError::InvalidPointerPosition)
            );
        }
    }

    #[test]
    fn linked_engine_rejects_input_without_a_connection() {
        let _exclusive = crate::ENGINE.lock().unwrap();
        for event in [
            InputEvent::PointerMove {
                delta_x: 1,
                delta_y: -1,
            },
            InputEvent::PointerPosition {
                x: 1,
                y: 1,
                width: 1920,
                height: 1080,
            },
            InputEvent::PointerButton {
                button: PointerButton::Left,
                pressed: true,
            },
            InputEvent::Key {
                virtual_key: NonZeroU8::new(b'A').unwrap(),
                pressed: true,
                modifiers: KeyModifiers::default(),
            },
            InputEvent::Scroll {
                axis: ScrollAxis::Vertical,
                units: 120,
            },
            InputEvent::Scroll {
                axis: ScrollAxis::Horizontal,
                units: -120,
            },
        ] {
            assert!(matches!(send(event), Err(InputError::Engine(code)) if code != 0));
        }
    }
}
