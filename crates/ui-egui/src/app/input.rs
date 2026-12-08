use super::{SheetApp, control};

impl SheetApp {
    /// Records capture geometry from the fresh raw frame, then offers exactly one pending synthetic batch and tracks whether it was applied.
    pub fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // Android: winit's backend never emits `ModifiersChanged`, so every chord and every
        // wheel or click modifier egui-winit would fill reads empty there. Stamp what the key
        // events report before anything else sees the frame's events.
        #[cfg(target_os = "android")]
        stamp_android_modifiers(&mut raw.events, &mut self.android_modifiers);
        // Capture geometry from this frame's real input before any synthetic event is added. This
        // runs on every native frame, including hidden/minimized logic-only ticks, so a resize,
        // DPI/zoom change, Wayland frame without `inner_rect`, or minimize/restore is recorded
        // even though egui's last UI pass still describes the old layout.
        let geometry = control::CaptureGeometry::from_raw_input(raw, ctx);
        control::note_capture_geometry(self, geometry);
        self.capture_geometry_from_raw = true;
        // One unapplied gesture step at a time. eframe retains an unconsumed `RawInput` for the
        // next pass and for a hidden logic-only tick, so the batch is offered once and survives
        // until a `ui` pass applies it (which pops it). Press and release stay distinct batches.
        //
        // A completed egui pass may have consumed the injected events without applying them: the
        // font gate returns before input handling, but `begin_pass` has already taken the events.
        // `cumulative_pass_nr` only advances when a pass ends, so a newer value with the batch
        // still pending means exactly that, and the step is offered again for the next real pass.
        let offer_batch = !self.synthetic_pending || self.synthetic_injected_at_pass.is_some_and(|pass| ctx.cumulative_pass_nr() > pass);
        if offer_batch && let Some(batch) = self.synthetic.front() {
            raw.events.extend(batch.iter().cloned());
            self.synthetic_pending = true;
            self.synthetic_injected_at_pass = Some(ctx.cumulative_pass_nr());
        }
        // Wayland never ends a wheel touch, so egui would keep an earlier Ctrl+wheel's Ctrl (#2213).
        // After the synthetic batch is added, so agent-sent wheel events are tracked too.
        if cfg!(all(unix, not(target_vendor = "apple"))) {
            crate::grid::end_stuck_ctrl_wheel(&mut raw.events, &mut self.ctrl_wheel);
        }
    }
}

/// Called only on Android, from [`SheetApp::raw_input_hook`]; everywhere else winit reports the
/// real modifiers, which this would only duplicate.
///
/// Android: winit's backend never emits `ModifiersChanged` (it ignores the meta state Android
/// carries on every `KeyEvent`), so egui-winit's own modifiers state — what shortcuts and the
/// wheel and click events read — is always empty. Track the modifier key events as they arrive,
/// fill every other event's `modifiers` with what was held when it fired, and end the frame with
/// a `ModifiersChanged` carrying the end state. The same function the sibling ports carry (it
/// originated in FilmCraft's Android port series, as WordCraft's and DeckCraft's do); the fix
/// belongs on the app side, where it is unit-testable — see `modifier_stamp_tests`.
#[cfg(any(target_os = "android", test))]
pub(crate) fn stamp_android_modifiers(events: &mut Vec<egui::Event>, held: &mut egui::Modifiers) {
    for event in events.iter_mut() {
        match event {
            // A lost focus clears the tracked state, so a modifier held while the app is
            // backgrounded cannot stick.
            egui::Event::WindowFocused(false) => *held = egui::Modifiers::NONE,
            egui::Event::Key { key: egui::Key::ControlLeft | egui::Key::ControlRight, pressed, .. } => {
                held.ctrl = *pressed;
                // As egui-winit itself does on every platform but macOS: the shortcut is Ctrl,
                // and COMMAND chords need `command` set.
                held.command = *pressed;
            }
            egui::Event::Key { key: egui::Key::ShiftLeft | egui::Key::ShiftRight, pressed, .. } => held.shift = *pressed,
            egui::Event::Key { key: egui::Key::AltLeft | egui::Key::AltRight, pressed, .. } => held.alt = *pressed,
            // The wheel and the buttons carry their own modifiers too (Ctrl + wheel zooms the
            // sheet, Ctrl + click adds to the object selection), and egui-winit fills them from
            // its own state — always empty here. Stamp them with what was held when they fired.
            egui::Event::Key { modifiers, .. } => *modifiers = *held,
            egui::Event::MouseWheel { modifiers, .. } | egui::Event::PointerButton { modifiers, .. } => {
                *modifiers = *held;
            }
            _ => {}
        }
    }
    // `held.command` mirrors ctrl here (COMMAND chords match). Appended last: egui applies
    // `ModifiersChanged` events in order, so the frame-level modifiers end up as this frame's
    // end state — not a stale value left in eframe's pending input buffer from an earlier frame.
    events.push(egui::Event::ModifiersChanged(*held));
}
