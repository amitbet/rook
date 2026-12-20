//! The page's input rules that don't need a browser: what's held (so it
//! can be let go when the page stops hearing about it), wheel steps, and
//! the canvas size the GPU can draw. [`crate`]'s `web` module applies
//! them to DOM events.

use std::collections::BTreeSet;

use rook_engine::InputEvent;

/// Keys and mouse buttons the game has been told are down. A page loses
/// their releases when focus leaves it (another window, a tab switch, a
/// browser dialog) or the button comes up outside the canvas, which
/// would leave a character walking; [`Held::release_all`] says they're
/// up then.
#[derive(Debug, Default)]
pub struct Held {
    keys: BTreeSet<String>,
    buttons: BTreeSet<u8>,
}

impl Held {
    /// Note `event`, and whether the game should get it: a release of
    /// something not held (its press went elsewhere, or it was already
    /// let go) is dropped, as is a press of something already held.
    pub fn note(&mut self, event: &InputEvent) -> bool {
        match event {
            InputEvent::Key { code, down: true } => self.keys.insert(code.clone()),
            InputEvent::Key { code, down: false } => self.keys.remove(code),
            InputEvent::MouseButton { button, down: true } => self.buttons.insert(*button),
            InputEvent::MouseButton {
                button,
                down: false,
            } => self.buttons.remove(button),
            _ => true,
        }
    }

    pub fn button_held(&self, button: u8) -> bool {
        self.buttons.contains(&button)
    }

    /// Releases for everything held, which is then held no more.
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let keys = std::mem::take(&mut self.keys)
            .into_iter()
            .map(|code| InputEvent::Key { code, down: false });
        let buttons =
            std::mem::take(&mut self.buttons)
                .into_iter()
                .map(|button| InputEvent::MouseButton {
                    button,
                    down: false,
                });
        keys.chain(buttons).collect()
    }
}

/// `WheelEvent.deltaMode`'s units.
const PIXELS: u32 = 0;
const LINES: u32 = 1;

/// Wheel steps (positive is forward, as Roblox's wheel is) for a wheel
/// event's `deltaY` in `delta_mode`'s units: a notch is about 100 pixels
/// in Chrome and Safari, and 3 lines in Firefox, which reports lines;
/// a page is one step. At most 3 an event, so a fast trackpad flick
/// doesn't zoom all the way.
pub fn wheel_steps(delta_y: f64, delta_mode: u32) -> f32 {
    let notches = match delta_mode {
        PIXELS => delta_y / 100.0,
        LINES => delta_y / 3.0,
        _ => delta_y,
    };
    (-notches).clamp(-3.0, 3.0) as f32
}

/// The size to draw a canvas shown `width` by `height` device pixels at,
/// when the GPU's textures can be at most `max` on a side: shrunk in
/// proportion to fit (and the browser stretches it back), never to 0.
pub fn fit(width: u32, height: u32, max: u32) -> (u32, u32) {
    let (width, height) = (width.max(1), height.max(1));
    let longest = width.max(height);
    if longest <= max {
        return (width, height);
    }
    let scale = f64::from(max) / f64::from(longest);
    let shrink = |n: u32| ((f64::from(n) * scale).floor() as u32).clamp(1, max);
    (shrink(width), shrink(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: &str, down: bool) -> InputEvent {
        InputEvent::Key {
            code: code.into(),
            down,
        }
    }

    #[test]
    fn what_is_held_is_let_go() {
        let mut held = Held::default();
        assert!(held.note(&key("W", true)));
        assert!(!held.note(&key("W", true)), "a repeat isn't a new press");
        assert!(held.note(&InputEvent::MouseButton {
            button: 2,
            down: true
        }));
        assert!(held.button_held(2));
        let released = held.release_all();
        assert_eq!(released.len(), 2);
        assert!(matches!(&released[0], InputEvent::Key { code, down: false } if code == "W"));
        assert!(matches!(
            released[1],
            InputEvent::MouseButton {
                button: 2,
                down: false
            }
        ));
        // The real releases that come later are dropped.
        assert!(!held.note(&key("W", false)));
        assert!(held.release_all().is_empty());
    }

    #[test]
    fn wheel_units() {
        assert_eq!(wheel_steps(100.0, 0), -1.0);
        assert_eq!(wheel_steps(-3.0, 1), 1.0);
        assert_eq!(wheel_steps(1.0, 2), -1.0);
        assert_eq!(wheel_steps(5000.0, 0), -3.0);
    }

    #[test]
    fn fits_the_gpu() {
        assert_eq!(fit(1920, 1080, 8192), (1920, 1080));
        assert_eq!(fit(16384, 4096, 8192), (8192, 2048));
        assert_eq!(fit(0, 0, 8192), (1, 1));
        assert_eq!(fit(100_000, 1, 8192), (8192, 1));
    }
}
