//! keyboard to 3DS button mapping

use winit::keyboard::{KeyCode, PhysicalKey};
use zakuro_core::services::hid::{InputState, PadState};

use crate::settings::Keys;

/// piles up key state between frames
#[derive(Default)]
pub struct Keyboard {
    keys: Keys,
    buttons: PadState,
    /// the buttons that went down since take_pressed last asked, held still or let go again
    pressed: PadState,
    /// the circle pad keys held, up, down, left, right
    circle: [bool; 4],
    /// the C stick's, same deal
    c_stick: [bool; 4],
    touch: Option<(u16, u16)>,
    /// how the mouse tilts the console, see InputState::tilt
    tilt: [f32; 2],
}

impl Keyboard {
    pub fn new(keys: Keys) -> Keyboard {
        Keyboard { keys, ..Keyboard::default() }
    }

    pub fn set_keys(&mut self, keys: Keys) {
        self.keys = keys;
        self.release();
    }

    /// lets go of everything, when the game stops seeing the keyboard
    pub fn release(&mut self) {
        self.buttons = PadState::default();
        self.pressed = PadState::default();
        self.circle = [false; 4];
        self.c_stick = [false; 4];
        self.touch = None;
        self.tilt = [0.0; 2];
    }

    fn button_for(&self, key: KeyCode) -> Option<PadState> {
        let keys = &self.keys;
        [
            (keys.a, PadState::A),
            (keys.b, PadState::B),
            (keys.x, PadState::X),
            (keys.y, PadState::Y),
            (keys.l, PadState::L),
            (keys.r, PadState::R),
            (keys.start, PadState::START),
            (keys.select, PadState::SELECT),
            (keys.up, PadState::UP),
            (keys.down, PadState::DOWN),
            (keys.left, PadState::LEFT),
            (keys.right, PadState::RIGHT),
            (keys.zl, PadState::ZL),
            (keys.zr, PadState::ZR),
        ]
        .into_iter()
        .find(|&(bound, _)| bound == key)
        .map(|(_, button)| button)
    }

    pub fn key(&mut self, key: PhysicalKey, pressed: bool) {
        let PhysicalKey::Code(code) = key else {
            return;
        };
        if let Some(button) = self.button_for(code) {
            // a key held down keeps repeating, it went down once
            if pressed && !self.buttons.contains(button) {
                self.pressed |= button;
            }
            self.buttons.set(button, pressed);
        }
        let circle = [self.keys.circle_up, self.keys.circle_down, self.keys.circle_left, self.keys.circle_right];
        let c_stick = [self.keys.c_up, self.keys.c_down, self.keys.c_left, self.keys.c_right];
        for (held, bound) in self.circle.iter_mut().zip(circle).chain(self.c_stick.iter_mut().zip(c_stick)) {
            if bound == code {
                *held = pressed;
            }
        }
    }

    /// records a click on the bottom screen, in screen pixels, or its release
    pub fn touch(&mut self, position: Option<(u16, u16)>) {
        self.touch = position;
    }

    /// records the tilt the mouse gives the console
    pub fn tilt(&mut self, tilt: [f32; 2]) {
        self.tilt = tilt;
    }

    /// the buttons that went down since the last call, for Taps
    pub fn take_pressed(&mut self) -> PadState {
        std::mem::take(&mut self.pressed)
    }

    pub fn state(&self) -> InputState {
        // holding two opposite keys cancels out, like a real stick would
        let axis = |plus: bool, minus: bool| plus as i8 as f32 - minus as i8 as f32;
        let [up, down, left, right] = self.circle;
        let [c_up, c_down, c_left, c_right] = self.c_stick;
        InputState {
            buttons: self.buttons,
            circle_x: axis(right, left),
            circle_y: axis(up, down),
            c_stick_x: axis(c_right, c_left),
            c_stick_y: axis(c_up, c_down),
            touch: self.touch,
            tilt: self.tilt,
        }
    }
}

/// presses too short to still be down when a step reads the buttons, kept down for the game to see, ZAKURO_KEEP_TAPS=steps
/// the buttons and the touch screen are read as they stand once a step, so a press and its release between two steps would be lost
pub struct Taps {
    /// the steps a press stays down at least, a game that reads the buttons every other step needs two
    steps: u32,
    /// the steps each button stays down still, by its bit
    buttons: [u32; 32],
    /// where the touch screen was touched last, and the steps it stays touched still
    touch: ((u16, u16), u32),
}

impl Taps {
    pub fn new(steps: u32) -> Taps {
        Taps { steps, buttons: [0; 32], touch: ((0, 0), 0) }
    }

    /// a step's input, w/ the buttons that went down and the touch that began since the step b4 kept for their steps
    pub fn keep(&mut self, mut input: InputState, pressed: PadState, touched: Option<(u16, u16)>) -> InputState {
        for (bit, left) in self.buttons.iter_mut().enumerate() {
            let button = PadState::from_bits_retain(1 << bit);
            if pressed.contains(button) {
                *left = self.steps;
            }
            if *left > 0 {
                *left -= 1;
                input.buttons |= button;
            }
        }
        if let Some(at) = touched {
            self.touch = (at, self.steps);
        }
        if self.touch.1 > 0 {
            self.touch.1 -= 1;
            // a finger still down is where it is now, one lifted where it was last
            self.touch.0 = input.touch.unwrap_or(self.touch.0);
            input.touch = Some(self.touch.0);
        }
        input
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// what the game gets to see of the A button and the touch screen over some steps
    fn seen(taps: &mut Taps, steps: &[(InputState, PadState, Option<(u16, u16)>)]) -> Vec<(bool, Option<(u16, u16)>)> {
        steps
            .iter()
            .map(|&(input, pressed, touched)| {
                let kept = taps.keep(input, pressed, touched);
                (kept.buttons.contains(PadState::A), kept.touch)
            })
            .collect()
    }

    #[test]
    fn a_press_let_go_within_a_step_stays_down_for_its_steps() {
        let up = InputState::default();
        let none = PadState::default();
        // down and up again b4 the first step, the buttons read as let go at every step
        let tap = [(up, PadState::A, None), (up, none, None), (up, none, None)];
        assert_eq!(seen(&mut Taps::new(1), &tap), [(true, None), (false, None), (false, None)]);
        assert_eq!(seen(&mut Taps::new(2), &tap), [(true, None), (true, None), (false, None)]);
    }

    #[test]
    fn a_held_button_is_let_go_when_the_player_lets_go() {
        let up = InputState::default();
        let down = InputState { buttons: PadState::A, ..up };
        let none = PadState::default();
        let held = [(down, PadState::A, None), (down, none, None), (down, none, None), (up, none, None)];
        for steps in [1, 2] {
            assert_eq!(seen(&mut Taps::new(steps), &held), [(true, None), (true, None), (true, None), (false, None)]);
        }
        // other buttons pass thru as they are
        let kept = Taps::new(2).keep(InputState { buttons: PadState::B | PadState::UP, circle_x: 0.5, ..up }, PadState::A, None);
        assert_eq!(kept.buttons, PadState::A | PadState::B | PadState::UP);
        assert_eq!(kept.circle_x, 0.5);
    }

    #[test]
    fn a_touch_lifted_within_a_step_stays_for_its_steps() {
        let up = InputState::default();
        let none = PadState::default();
        let tap = [(up, none, Some((10, 20))), (up, none, None), (up, none, None)];
        assert_eq!(seen(&mut Taps::new(1), &tap), [(false, Some((10, 20))), (false, None), (false, None)]);
        assert_eq!(seen(&mut Taps::new(2), &tap), [(false, Some((10, 20))), (false, Some((10, 20))), (false, None)]);
        // a finger that moved on b4 it lifted leaves the touch where it was last
        let moved = InputState { touch: Some((30, 40)), ..up };
        let drag = [(moved, none, Some((10, 20))), (up, none, None), (up, none, None)];
        assert_eq!(seen(&mut Taps::new(2), &drag), [(false, Some((30, 40))), (false, Some((30, 40))), (false, None)]);
    }

    #[test]
    fn keys_that_went_down_are_told_once() {
        let mut keyboard = Keyboard::new(Keys { a: KeyCode::KeyP, ..Keys::default() });
        keyboard.key(PhysicalKey::Code(KeyCode::KeyP), true);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyP), true);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyP), false);
        assert!(!keyboard.state().buttons.contains(PadState::A));
        assert_eq!(keyboard.take_pressed(), PadState::A);
        assert_eq!(keyboard.take_pressed(), PadState::default());
    }

    #[test]
    fn keys_press_the_buttons_they_are_bound_to() {
        let mut keyboard = Keyboard::new(Keys { a: KeyCode::KeyP, ..Keys::default() });
        keyboard.key(PhysicalKey::Code(KeyCode::KeyP), true);
        assert!(keyboard.state().buttons.contains(PadState::A));
        keyboard.key(PhysicalKey::Code(KeyCode::KeyX), true);
        assert!(!keyboard.state().buttons.contains(PadState::B), "X is no longer bound to anything");
    }

    #[test]
    fn the_c_stick_keys_push_the_c_stick() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.key(PhysicalKey::Code(KeyCode::KeyT), true);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyF), true);
        keyboard.key(PhysicalKey::Code(KeyCode::Digit2), true);
        let state = keyboard.state();
        assert_eq!((state.c_stick_x, state.c_stick_y), (-1.0, 1.0));
        assert_eq!((state.circle_x, state.circle_y), (0.0, 0.0));
        assert!(state.buttons.contains(PadState::ZR));
    }

    #[test]
    fn opposite_circle_keys_cancel_out() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.key(PhysicalKey::Code(KeyCode::KeyJ), true);
        assert_eq!(keyboard.state().circle_x, -1.0);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyL), true);
        assert_eq!(keyboard.state().circle_x, 0.0);
        keyboard.release();
        assert_eq!(keyboard.state().circle_x, 0.0);
    }
}
