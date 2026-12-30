//! Input, forwarded to clients.
//!
//! The old `src/compositor.rs` left this as `// TBD`, which is why nothing
//! launched under it could ever be typed into. Keyboard goes to the focused
//! surface; pointer motion and buttons go to whatever is under the cursor,
//! and clicking focuses.

use std::{cell::RefCell, collections::HashSet};

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyState, KeyboardKeyEvent, Keycode, PointerAxisEvent, PointerButtonEvent,
    },
    input::{
        keyboard::{keysyms, FilterResult, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    utils::{Clock, Logical, Monotonic, Point, SERIAL_COUNTER},
};

use crate::state::{Alpenglowed, CompIpcCommand, CompLayoutAction};

fn shortcut_command(
    state: KeyState,
    modifiers: &ModifiersState,
    sym: u32,
) -> Option<CompIpcCommand> {
    if state != KeyState::Pressed
        || !modifiers.logo
        || modifiers.ctrl
        || modifiers.iso_level3_shift
        || modifiers.iso_level5_shift
    {
        return None;
    }
    let action = match (sym, modifiers.alt, modifiers.shift) {
        (keysyms::KEY_space, false, false) => {
            return Some(CompIpcCommand::DesktopAction("apps".to_string()));
        }
        (keysyms::KEY_m | keysyms::KEY_M, false, false) => {
            return Some(CompIpcCommand::CycleWindowMode);
        }
        (keysyms::KEY_q | keysyms::KEY_Q, false, false) => CompLayoutAction::CloseFocused,
        (keysyms::KEY_v | keysyms::KEY_V, false, false) => CompLayoutAction::ToggleFloat,
        (keysyms::KEY_r | keysyms::KEY_R, false, false) => CompLayoutAction::CycleColumnWidth,
        (keysyms::KEY_f | keysyms::KEY_F, false, false) => CompLayoutAction::MaximizeColumn,
        (keysyms::KEY_f | keysyms::KEY_F, false, true) => CompLayoutAction::ToggleFullscreen,
        // Logo+Comma belongs to shell settings; consume uses Logo+Shift+Comma (< on US).
        (keysyms::KEY_comma | keysyms::KEY_less, false, true) => {
            CompLayoutAction::ConsumeWindowIntoColumn
        }
        (keysyms::KEY_period, false, false) => CompLayoutAction::ExpelWindowFromColumn,
        (keysyms::KEY_h | keysyms::KEY_H | keysyms::KEY_Left, false, false) => {
            CompLayoutAction::FocusColumnLeft
        }
        (keysyms::KEY_h | keysyms::KEY_H | keysyms::KEY_Left, false, true) => {
            CompLayoutAction::MoveColumnLeft
        }
        (keysyms::KEY_l | keysyms::KEY_L | keysyms::KEY_Right, false, false) => {
            CompLayoutAction::FocusColumnRight
        }
        (keysyms::KEY_l | keysyms::KEY_L | keysyms::KEY_Right, false, true) => {
            CompLayoutAction::MoveColumnRight
        }
        // The compositor owns these snap keys, ahead of the shell's nudge bindings.
        (keysyms::KEY_Left, true, false) => CompLayoutAction::SnapLeftHalf,
        (keysyms::KEY_Right, true, false) => CompLayoutAction::SnapRightHalf,
        (keysyms::KEY_Up, false, false) => CompLayoutAction::Maximize,
        (keysyms::KEY_Down, false, false) => CompLayoutAction::Restore,
        _ => return None,
    };
    Some(CompIpcCommand::Layout(action))
}

#[derive(Default)]
struct ShortcutState {
    suppressed_keys: HashSet<Keycode>,
}

impl ShortcutState {
    fn filter(
        &mut self,
        keycode: Keycode,
        state: KeyState,
        modifiers: &ModifiersState,
        sym: u32,
    ) -> FilterResult<Option<CompIpcCommand>> {
        // Smithay 0.7 forwards releases even when the corresponding press was intercepted.
        if state == KeyState::Released && self.suppressed_keys.remove(&keycode) {
            return FilterResult::Intercept(None);
        }
        if let Some(command) = shortcut_command(state, modifiers, sym) {
            self.suppressed_keys.insert(keycode);
            return FilterResult::Intercept(Some(command));
        }
        if self.suppressed_keys.contains(&keycode) {
            return FilterResult::Intercept(None);
        }
        FilterResult::Forward
    }
}

impl Alpenglowed {
    fn pointer_motion(&mut self, location: Point<f64, Logical>, time: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let under = self.surface_under(location);
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
    }

    pub(crate) fn refresh_pointer_focus(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        // A drag keeps its original target until the last button is released.
        if !pointer.is_grabbed() {
            let time = Clock::<Monotonic>::new().now().as_millis();
            self.pointer_motion(pointer.current_location(), time);
        }
    }

    #[cfg_attr(not(feature = "winit"), allow(dead_code))]
    pub fn process_input<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let press_state = event.state();
                let Some(keyboard) = self.seat.get_keyboard() else {
                    return;
                };
                let keycode = event.key_code();
                let intercepted = keyboard.input::<Option<CompIpcCommand>, _>(
                    self,
                    keycode,
                    press_state,
                    serial,
                    time,
                    |data, modifiers, handle| {
                        data.seat
                            .user_data()
                            .get_or_insert(|| RefCell::new(ShortcutState::default()))
                            .borrow_mut()
                            .filter(keycode, press_state, modifiers, handle.modified_sym().raw())
                    },
                );
                if let Some(Some(cmd)) = intercepted {
                    if let Err(error) = self.handle_ipc_command(cmd) {
                        tracing::warn!(%error, "keybinding command failed");
                    }
                } else if intercepted.is_none() && press_state == KeyState::Pressed {
                    self.last_press = keyboard.current_focus().map(|surface| (serial, surface));
                }
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let Some(output) = self.space.outputs().next().cloned() else {
                    return;
                };
                let Some(geometry) = self.space.output_geometry(&output) else {
                    return;
                };
                let position = geometry.loc.to_f64() + event.position_transformed(geometry.size);
                self.pointer_motion(position, event.time_msec());
            }
            InputEvent::PointerButton { event } => {
                let button = event.button_code();
                let state = event.state();
                let Some(pointer) = self.seat.get_pointer() else {
                    return;
                };
                // A client can commit new geometry after the layout's configure.
                if state == ButtonState::Pressed {
                    self.refresh_pointer_focus();
                }
                let serial = SERIAL_COUNTER.next_serial();
                if state == ButtonState::Pressed {
                    if let Some(surface) = pointer.current_focus() {
                        if self.can_focus_surface(&surface) {
                            if let Some(keyboard) = self.seat.get_keyboard() {
                                keyboard.set_focus(self, Some(surface), serial);
                            }
                        }
                    }
                    self.last_press = pointer.current_focus().map(|surface| (serial, surface));
                }
                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
                if state == ButtonState::Released {
                    self.refresh_pointer_focus();
                }
            }
            InputEvent::PointerAxis { event } => {
                let mut frame = AxisFrame::new(event.time_msec()).source(AxisSource::Wheel);
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    if let Some(value) = event.amount(axis) {
                        frame = frame.value(axis, value);
                    }
                }
                let Some(pointer) = self.seat.get_pointer() else {
                    return;
                };
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CompIpcCommand::{CycleWindowMode, DesktopAction, Layout};
    use CompLayoutAction::*;

    #[test]
    fn intercepted_key_release_stays_suppressed_after_modifiers_change() {
        let mut shortcuts = ShortcutState::default();
        let keycode = Keycode::from(55_u32);
        let logo = ModifiersState {
            logo: true,
            ..Default::default()
        };
        let plain = ModifiersState::default();
        assert!(matches!(
            shortcuts.filter(keycode, KeyState::Pressed, &logo, keysyms::KEY_v),
            FilterResult::Intercept(Some(Layout(ToggleFloat)))
        ));
        assert!(matches!(
            shortcuts.filter(keycode, KeyState::Pressed, &plain, keysyms::KEY_v),
            FilterResult::Intercept(None)
        ));
        assert!(matches!(
            shortcuts.filter(keycode, KeyState::Released, &plain, keysyms::KEY_V),
            FilterResult::Intercept(None)
        ));
        assert!(matches!(
            shortcuts.filter(keycode, KeyState::Pressed, &plain, keysyms::KEY_v),
            FilterResult::Forward
        ));
        assert!(matches!(
            shortcuts.filter(keycode, KeyState::Released, &plain, keysyms::KEY_v),
            FilterResult::Forward
        ));
    }

    #[test]
    fn forwarded_key_release_is_not_suppressed_when_logo_is_pressed_later() {
        let mut shortcuts = ShortcutState::default();
        let keycode = Keycode::from(55_u32);
        let plain = ModifiersState::default();
        let logo = ModifiersState {
            logo: true,
            ..Default::default()
        };
        assert!(matches!(
            shortcuts.filter(keycode, KeyState::Pressed, &plain, keysyms::KEY_v),
            FilterResult::Forward
        ));
        assert!(matches!(
            shortcuts.filter(keycode, KeyState::Released, &logo, keysyms::KEY_v),
            FilterResult::Forward
        ));
    }

    #[test]
    fn plain_shortcuts_reject_extra_modifiers_and_releases() {
        let bindings = [
            (keysyms::KEY_space, DesktopAction("apps".into())),
            (keysyms::KEY_m, CycleWindowMode),
            (keysyms::KEY_q, Layout(CloseFocused)),
            (keysyms::KEY_v, Layout(ToggleFloat)),
            (keysyms::KEY_r, Layout(CycleColumnWidth)),
            (keysyms::KEY_period, Layout(ExpelWindowFromColumn)),
            (keysyms::KEY_Up, Layout(Maximize)),
            (keysyms::KEY_Down, Layout(Restore)),
        ];
        for (sym, command) in bindings {
            for mask in 0..64 {
                let modifiers = ModifiersState {
                    logo: mask & 1 != 0,
                    ctrl: mask & 2 != 0,
                    alt: mask & 4 != 0,
                    shift: mask & 8 != 0,
                    iso_level3_shift: mask & 16 != 0,
                    iso_level5_shift: mask & 32 != 0,
                    ..Default::default()
                };
                assert_eq!(
                    shortcut_command(KeyState::Pressed, &modifiers, sym),
                    (mask == 1).then(|| command.clone()),
                    "sym={sym:#x}, mask={mask}"
                );
                assert_eq!(shortcut_command(KeyState::Released, &modifiers, sym), None);
            }
        }
    }

    #[test]
    fn column_and_snap_shortcuts_require_their_exact_modifiers() {
        for (sym, shift, alt, action) in [
            (keysyms::KEY_h, false, false, FocusColumnLeft),
            (keysyms::KEY_l, false, false, FocusColumnRight),
            (keysyms::KEY_Left, false, false, FocusColumnLeft),
            (keysyms::KEY_Right, false, false, FocusColumnRight),
            (keysyms::KEY_H, true, false, MoveColumnLeft),
            (keysyms::KEY_L, true, false, MoveColumnRight),
            (keysyms::KEY_Left, true, false, MoveColumnLeft),
            (keysyms::KEY_Right, true, false, MoveColumnRight),
            (keysyms::KEY_Left, false, true, SnapLeftHalf),
            (keysyms::KEY_Right, false, true, SnapRightHalf),
            (keysyms::KEY_f, false, false, MaximizeColumn),
            (keysyms::KEY_F, true, false, ToggleFullscreen),
            (keysyms::KEY_less, true, false, ConsumeWindowIntoColumn),
            (keysyms::KEY_comma, true, false, ConsumeWindowIntoColumn),
        ] {
            let modifiers = ModifiersState {
                logo: true,
                shift,
                alt,
                ..Default::default()
            };
            assert_eq!(
                shortcut_command(KeyState::Pressed, &modifiers, sym),
                Some(Layout(action))
            );
            let with_ctrl = ModifiersState {
                ctrl: true,
                ..modifiers
            };
            assert_eq!(shortcut_command(KeyState::Pressed, &with_ctrl, sym), None);
        }
    }

    #[test]
    fn shell_settings_and_alt_bindings_are_forwarded() {
        let logo = ModifiersState {
            logo: true,
            ..Default::default()
        };
        assert_eq!(
            shortcut_command(KeyState::Pressed, &logo, keysyms::KEY_comma),
            None
        );
        for sym in [
            keysyms::KEY_v,
            keysyms::KEY_V,
            keysyms::KEY_h,
            keysyms::KEY_H,
            keysyms::KEY_r,
            keysyms::KEY_R,
            keysyms::KEY_l,
            keysyms::KEY_f,
            keysyms::KEY_m,
            keysyms::KEY_Up,
            keysyms::KEY_Down,
        ] {
            for shift in [false, true] {
                let modifiers = ModifiersState {
                    alt: true,
                    shift,
                    ..logo
                };
                assert_eq!(shortcut_command(KeyState::Pressed, &modifiers, sym), None);
            }
        }
        for sym in [keysyms::KEY_Left, keysyms::KEY_Right, keysyms::KEY_less] {
            let modifiers = ModifiersState {
                alt: true,
                shift: true,
                ..logo
            };
            assert_eq!(shortcut_command(KeyState::Pressed, &modifiers, sym), None);
        }
    }
}
