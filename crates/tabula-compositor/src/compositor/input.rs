use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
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
                let state = event.state();

                if state == ButtonState::Pressed && !pointer.is_grabbed() {
                    let clicked = self
                        .space
                        .element_under(pointer.current_location())
                        .map(|(window, _)| window.clone());
                    if let Some(window) = clicked {
                        self.focus(Some(&window));
                    }
                }

                pointer.button(
                    self,
                    &ButtonEvent {
                        button: event.button_code(),
                        state,
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event } => {
                let source = event.source();
                let mut frame = AxisFrame::new(event.time_msec()).source(source);

                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let steps = event.amount_v120(axis);
                    let amount = event
                        .amount(axis)
                        .or(steps.map(|steps| steps * WHEEL_STEP / V120_PER_STEP));
                    match amount {
                        Some(0.0) if source == AxisSource::Finger => frame = frame.stop(axis),
                        Some(amount) if amount != 0.0 => {
                            frame = frame.value(axis, amount);
                            if let Some(steps) = steps {
                                frame = frame.v120(axis, steps as i32);
                            }
                        }
                        _ => {}
                    }
                }

                let pointer = self.pointer.clone();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }
}
