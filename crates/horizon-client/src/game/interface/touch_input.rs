//! Fingers on the screen: in play they drive [`TouchControls`], whose controller state joins the
//! pads' in `poll_pads`; on a screen, the first finger is the mouse.
use super::event_loop::EventLoopCtl;
use super::{Game, Screen};
use horizon_client::gamepad::{Button, PadState};
use horizon_client::hud::HudBatch;
use horizon_client::keybinds;
use horizon_client::touch::{self, TouchControls};
use horizon_client_input::held::Source;
use std::time::Instant;
use winit::event::{ElementState, MouseButton, Touch, TouchPhase, WindowEvent};
use winit::keyboard::{Key, KeyCode, NamedKey};

#[derive(Default)]
pub(super) struct TouchState {
    controls: TouchControls,
    /// A finger has touched the screen: the controls are loaded, drawn and read.
    used: bool,
    menu_finger: Option<u64>,
    drawn_at: Option<Instant>,
    /// Custom keys let go in the tick they were pressed, held until the next one.
    late_releases: Vec<String>,
    pressed_at: std::collections::HashMap<String, u64>,
}

impl TouchState {
    pub(super) fn used(&self) -> bool {
        self.used
    }
}

/// Whether a finger goes to the controls (`true`) or stands in for the mouse. A finger keeps the
/// side it landed on until it lifts, so a screen opening or closing under it loses no release.
fn goes_to_controls(owned: bool, menu_finger: bool, in_menu: bool) -> bool {
    owned || (!menu_finger && !in_menu)
}

impl Game<'_> {
    fn touch_in_menu(&self) -> bool {
        self.screen != Screen::Playing || self.title.is_some() || self.pad_in_menu()
    }

    fn touch_surface(&self) -> Option<[u32; 2]> {
        match (&self.renderer, &self.window) {
            (Some(renderer), _) => Some([renderer.config.width, renderer.config.height]),
            (None, Some(window)) => {
                let size = window.inner_size();
                Some([size.width, size.height])
            }
            (None, None) => None,
        }
    }

    pub(super) fn touch_event(&mut self, event_loop: &dyn EventLoopCtl, touch: Touch) {
        let Some(size) = self.touch_surface() else {
            return;
        };
        if !self.pad.touch.used {
            self.pad.touch.controls.settings = self.merged_touch_settings();
            self.pad.touch.used = true;
        }
        self.pad.touch.controls.viewport(size[0], size[1]);
        let owned = self.pad.touch.controls.owns_pointer(touch.id);
        let menu_finger = self.pad.touch.menu_finger == Some(touch.id);
        if goes_to_controls(owned, menu_finger, self.touch_in_menu()) {
            self.touch_play(size, touch);
        } else {
            self.touch_menu(event_loop, touch);
        }
    }

    /// Android's Back key or gesture does what Escape does where the player is. Returns whether
    /// the event was it.
    pub(super) fn touch_back(&mut self, event: &WindowEvent) -> bool {
        let back = matches!(event, WindowEvent::KeyboardInput { event, .. }
            if event.state == ElementState::Pressed
                && event.logical_key == Key::Named(NamedKey::BrowserBack));
        if !back || !(cfg!(target_os = "android") || self.pad.touch.used) || self.scripted_run() {
            return false;
        }
        self.touch_release();
        let result = if self.screen == Screen::Playing && !self.touch_in_menu() {
            self.key_pressed(KeyCode::Escape, KeyCode::Escape)
        } else {
            self.pad_back()
        };
        if let Err(error) = result {
            log::warn!("Touch back: {error}");
        }
        true
    }

    fn touch_menu(&mut self, event_loop: &dyn EventLoopCtl, touch: Touch) {
        let held = self.pad.touch.menu_finger;
        let state = match touch.phase {
            TouchPhase::Started if held.is_none() => {
                self.pad.touch.menu_finger = Some(touch.id);
                Some(ElementState::Pressed)
            }
            TouchPhase::Moved if held == Some(touch.id) => None,
            TouchPhase::Ended | TouchPhase::Cancelled if held == Some(touch.id) => {
                self.pad.touch.menu_finger = None;
                Some(ElementState::Released)
            }
            _ => return,
        };
        self.handle_window_event_inner(
            event_loop,
            WindowEvent::CursorMoved {
                device_id: touch.device_id,
                position: touch.location,
            },
        );
        if let Some(state) = state {
            self.handle_window_event_inner(
                event_loop,
                WindowEvent::MouseInput {
                    device_id: touch.device_id,
                    state,
                    button: MouseButton::Left,
                },
            );
        }
    }

    fn touch_play(&mut self, size: [u32; 2], touch: Touch) {
        if touch.phase == TouchPhase::Cancelled {
            self.touch_release();
            return;
        }
        let started = touch.phase == TouchPhase::Started;
        let point = [
            touch.location.x as f32 / size[0].max(1) as f32,
            touch.location.y as f32 / size[1].max(1) as f32,
        ];
        self.pad.in_use = true;
        if !self.captured && self.focused && !self.touch_in_menu() {
            self.capture(true);
        }
        if started {
            let batch = HudBatch::new(size, self.settings.gui_scale_inputs());
            let gui = [
                touch.location.x as f32 / batch.scale,
                touch.location.y as f32 / batch.scale,
            ];
            if let Some(slot) = touch::hotbar_slot(batch.width, batch.height, gui)
                && !self.pad.touch.controls.control_at_point(point)
            {
                self.selected = slot;
                self.pad.touch.controls.ignore(touch.id);
                return;
            }
            self.touch_read_held_item();
        }
        let raw = self.pad.touch.controls.update(
            touch.id,
            point,
            started,
            touch.phase == TouchPhase::Ended,
        );
        self.touch_custom_keys();
        let delta = touch::camera_delta_with_mouse(
            raw,
            size[0],
            size[1],
            &self.pad.touch.controls.settings,
            self.settings.sensitivity,
            self.settings.invert_x,
            self.settings.invert_y,
            self.zoom_turn_scale() as f32,
        );
        if delta != [0.0, 0.0] {
            self.tutorial
                .mouse(f64::from(delta[0]), f64::from(delta[1]));
            self.turn_player(f64::from(delta[0]) / 0.15, f64::from(delta[1]) / 0.15);
        }
        self.touch_requests();
    }

    fn touch_requests(&mut self) {
        let controls = &mut self.pad.touch.controls;
        let chat = std::mem::take(&mut controls.chat_requested);
        let settings = std::mem::take(&mut controls.settings_requested);
        let debug = std::mem::take(&mut controls.debug_requested);
        let perspective = std::mem::take(&mut controls.perspective_requested);
        if std::mem::take(&mut controls.clicked) || chat || settings || debug || perspective {
            self.audio.play_button_click();
        }
        if chat {
            self.touch_release();
            self.touch_key(KeyCode::KeyT);
        } else if settings {
            self.touch_release();
            self.open_options(false);
        } else if debug {
            use horizon_client::debug_keys::KeyAction;
            self.debug_key(KeyCode::F3, KeyAction::Press);
            self.debug_key(KeyCode::F3, KeyAction::Release);
        } else if perspective {
            self.touch_key(KeyCode::F5);
        }
    }

    fn touch_key(&mut self, key: KeyCode) {
        if let Err(error) = self.key_pressed(key, key) {
            log::warn!("Touch key: {error}");
        }
    }

    fn touch_read_held_item(&mut self) {
        let projectile = self
            .held()
            .is_some_and(|stack| touch::projectile_crosshair(&stack.item));
        let holds = self.touch_item_held_use();
        let controls = &mut self.pad.touch.controls;
        controls.projectile_crosshair = projectile;
        controls.hold_uses_item = holds;
    }

    fn touch_item_held_use(&self) -> bool {
        self.held().is_some_and(|stack| {
            if touch::item_uses_on_tap(&stack.item) {
                return false;
            }
            self.items().get(&stack.item).is_some_and(|info| {
                super::remote::item_has_use(info)
                    || info.bundle
                    || self.blocks_attacks(stack).is_some()
            })
        })
    }

    /// The touch controls' controller state for this poll.
    pub(super) fn touch_poll(&mut self) -> PadState {
        if !self.pad.touch.used {
            return PadState::default();
        }
        self.touch_late_releases();
        if self.touch_in_menu() {
            self.pad.touch.controls.clear_world_gesture();
            self.touch_custom_keys();
            return PadState::default();
        }
        self.touch_read_held_item();
        let shield = self
            .held()
            .into_iter()
            .chain(self.offhand.as_ref())
            .any(|stack| self.blocks_attacks(stack).is_some());
        let flying = self.player.as_ref().is_some_and(|p| p.flying);
        let swimming = self.player.as_ref().is_some_and(|p| p.swimming);
        let mounted = self.riding.is_some();
        let sneaking = self.keys.raw(&KeyCode::ShiftLeft);
        let controls = &mut self.pad.touch.controls;
        controls.force_crosshair = true;
        controls.shield_available = shield;
        controls.vertical_movement = flying;
        controls.swimming = swimming;
        controls.mounted = mounted;
        controls.sneaking = sneaking;
        let mut state = controls.poll_state();
        let raised = shield
            && if controls.settings.shield_button {
                controls.shield_held()
            } else {
                controls.sneaking || state.held(Button::RightStick)
            };
        if raised {
            state.triggers[0] = 1.0;
        }
        if let Some(held_use) = controls.take_tap() {
            if self.entity_targeted() && self.using.is_none() {
                if self.remote.is_some() {
                    self.remote_start_attack();
                } else {
                    self.attack();
                }
            } else if !held_use {
                state.triggers[0] = 1.0;
            }
        }
        state
    }

    fn touch_custom_keys(&mut self) {
        for (token, down) in self.pad.touch.controls.key_events() {
            if down {
                self.pad.touch.late_releases.retain(|t| *t != token);
                self.pad.touch.pressed_at.insert(token.clone(), self.ticks);
            } else if self.pad.touch.pressed_at.get(&token) == Some(&self.ticks) {
                self.pad.touch.late_releases.push(token);
                continue;
            }
            self.touch_token(&token, down);
        }
    }

    fn touch_late_releases(&mut self) {
        for token in std::mem::take(&mut self.pad.touch.late_releases) {
            if self.pad.touch.pressed_at.get(&token) == Some(&self.ticks) {
                self.pad.touch.late_releases.push(token);
            } else {
                self.touch_token(&token, false);
            }
        }
    }

    /// One press or release of what a custom button names: a key mapping, a key, a mouse
    /// button or a hotbar step.
    fn touch_token(&mut self, token: &str, down: bool) {
        let name = match token.strip_prefix("action:") {
            Some(mapping) => keybinds::KeyBinds::default_of(mapping),
            None => token,
        };
        let result = if let Some(key) = keybinds::key_code(name) {
            self.mapped_key(key, down, false, key, Source::Pad)
        } else if let Some(button) = keybinds::mouse_button(name) {
            self.play_mouse(button, down)
        } else {
            if down {
                let step = match name {
                    "mouse.scroll.up" => 8,
                    "mouse.scroll.down" => 1,
                    _ => 0,
                };
                self.selected = (self.selected + step) % 9;
            }
            Ok(())
        };
        if let Err(error) = result {
            log::warn!("Touch button {token}: {error}");
        }
    }

    /// Lets go of every finger: the window lost focus or a screen takes over.
    pub(super) fn touch_release(&mut self) {
        self.pad.touch.controls.clear();
        self.pad.touch.menu_finger = None;
        self.touch_custom_keys();
        for token in std::mem::take(&mut self.pad.touch.late_releases) {
            self.touch_token(&token, false);
        }
    }

    pub(super) fn touch_overlay_shown(&self) -> bool {
        self.pad.touch.used && !self.ui.hide_gui && !self.touch_in_menu()
    }

    pub(super) fn draw_touch(&mut self, hud: &mut HudBatch, size: [u32; 2]) {
        let now = Instant::now();
        let elapsed = self
            .pad
            .touch
            .drawn_at
            .replace(now)
            .map_or(0.0, |at| now.duration_since(at).as_secs_f32());
        if !self.touch_overlay_shown() {
            return;
        }
        let controls = &mut self.pad.touch.controls;
        controls.viewport(size[0], size[1]);
        controls.force_crosshair = true;
        controls.in_menu = false;
        controls.update_visibility(true, elapsed);
        controls.draw(hud, &self.gui.atlas);
    }
}

#[cfg(test)]
mod tests {
    use super::goes_to_controls;

    #[test]
    fn a_finger_keeps_the_side_it_landed_on() {
        assert!(goes_to_controls(false, false, false));
        assert!(!goes_to_controls(false, false, true));
        assert!(goes_to_controls(true, false, true));
        assert!(!goes_to_controls(false, true, false));
    }
}
