use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
        PointerAxisEvent, PointerButtonEvent,
    },
    input::{
        keyboard::FilterResult,
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    utils::SERIAL_COUNTER,
};

use super::state::State;

/// Scroll distance, in logical pixels, of one wheel detent.
const WHEEL_STEP: f64 = 15.0;
const V120_PER_STEP: f64 = 120.0;

impl State {
    pub fn process_input_event<B: InputBackend>(&mut self, event: InputEvent<B>) {
        match event {
            InputEvent::Keyboard { event } => {
                let keyboard = self.keyboard.clone();
                // A key that was held when the host window lost focus has been released for
                // the clients already. The host may still report the real release later.
                if event.state() == KeyState::Released
                    && !keyboard.pressed_keys().contains(&event.key_code())
                {
                    return;
                }
                keyboard.input::<(), _>(
                    self,
                    event.key_code(),
                    event.state(),
                    SERIAL_COUNTER.next_serial(),
                    event.time_msec(),
                    |_, _, _| FilterResult::Forward,
                );
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let Some(output) = self.space.outputs().next() else {
                    return;
                };
                let Some(geometry) = self.space.output_geometry(output) else {
                    return;
                };
                let location = event.position_transformed(geometry.size) + geometry.loc.to_f64();

                let pointer = self.pointer.clone();
                let under = self.surface_under(location);
                pointer.motion(
                    self,
                    under,
                    &MotionEvent {
                        location,
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerButton { event } => {
                let pointer = self.pointer.clone();
                pointer.button(
                    self,
                    &ButtonEvent {
                        button: event.button_code(),
                        state: event.state(),
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event } => {
                let mut frame = AxisFrame::new(event.time_msec()).source(event.source());

                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let steps = event.amount_v120(axis);
                    let amount = event
                        .amount(axis)
                        .or(steps.map(|steps| steps * WHEEL_STEP / V120_PER_STEP));
                    if let Some(amount) = amount.filter(|amount| *amount != 0.0) {
                        frame = frame.value(axis, amount);
                        if let Some(steps) = steps {
                            frame = frame.v120(axis, steps as i32);
                        }
                    }
                }

                let pointer = self.pointer.clone();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }

    /// Releases every key that is down. The host stops reporting keys once its window loses
    /// focus, so without this a key held at that moment would stay down for the clients: a
    /// letter would repeat and a modifier would stick.
    pub fn release_keys(&mut self) {
        let keyboard = self.keyboard.clone();
        let time = self.now_msec();
        for key in keyboard.pressed_keys() {
            keyboard.input::<(), _>(
                self,
                key,
                KeyState::Released,
                SERIAL_COUNTER.next_serial(),
                time,
                |_, _, _| FilterResult::Forward,
            );
        }
    }
}
