//! Where the sounds go (the "Inject into" picker), Stop all, what's playing, and the volumes.

use eframe::egui;

use crate::app::targets::{NO_APPS_HINT, VIRTUAL_MIC_HINT, VIRTUAL_MIC_LABEL, label};
use crate::app::{Action, AppState, Setting};
use crate::config::Injection;

const PICKER_WIDTH: f32 = 200.0;
const SLIDER_WIDTH: f32 = 80.0;

pub fn show(ui: &mut egui::Ui, state: &AppState, actions: &mut Vec<Action>) {
    egui::Panel::bottom("bottom")
        .frame(super::style::bar_frame(ui.style()))
        .show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                target_picker(ui, state, actions);
                ui.separator();
                let stop = egui::Button::new("⏹ Stop all");
                if ui.add_enabled(!state.playing.is_empty(), stop).clicked() {
                    actions.push(Action::StopAll);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    volumes(ui, state, actions);
                    ui.separator();
                    // What's left between Stop all and the volumes.
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        now_playing(ui, state);
                    });
                });
            });
            ui.add_space(4.0);
        });
}

fn now_playing(ui: &mut egui::Ui, state: &AppState) {
    let names = state.now_playing();
    if names.is_empty() {
        ui.add(egui::Label::new(egui::RichText::new("Nothing playing").weak()).truncate());
    } else {
        ui.add(egui::Label::new(format!("▶ {}", names.join(", "))).truncate());
    }
}

/// Laid out right to left: call volume rightmost.
fn volumes(ui: &mut egui::Ui, state: &AppState, actions: &mut Vec<Action>) {
    let settings = &state.config.settings;
    if let Some(volume) = volume_slider(ui, settings.call_volume, true, "Call volume") {
        actions.push(Action::ChangeSetting(Setting::CallVolume(volume)));
    }
    ui.label("📞 Call");
    ui.separator();
    let local = volume_slider(
        ui,
        settings.local_volume,
        settings.local_enabled,
        "Local volume",
    );
    if let Some(volume) = local {
        actions.push(Action::ChangeSetting(Setting::LocalVolume(volume)));
    }
    let mut local_enabled = settings.local_enabled;
    if ui.checkbox(&mut local_enabled, "🔊 Local").changed() {
        actions.push(Action::ChangeSetting(Setting::LocalEnabled(local_enabled)));
    }
}

/// Returns the new volume when it changed.
fn volume_slider(ui: &mut egui::Ui, volume: f32, enabled: bool, name: &str) -> Option<f32> {
    let mut volume = volume;
    ui.spacing_mut().slider_width = SLIDER_WIDTH;
    let slider = egui::Slider::new(&mut volume, 0.0..=1.0).show_value(false);
    let response = ui.add_enabled(enabled, slider).accessible_name(name);
    response.changed().then_some(volume)
}

/// "Inject into:" the virtual microphone, an app, or nothing.
fn target_picker(ui: &mut egui::Ui, state: &AppState, actions: &mut Vec<Action>) {
    let virtual_mic = state.config.injection == Injection::VirtualMic;
    let saved = state.config.target.as_ref();
    let selected = state.targets.linked_app().map(|app| app.node_id);
    let caption = ui.label("Inject into:");
    ui.add_enabled_ui(state.audio_available, |ui| {
        let selected_text = if virtual_mic {
            VIRTUAL_MIC_LABEL.to_owned()
        } else {
            state.targets.selected_label(saved)
        };
        let combo = egui::ComboBox::from_id_salt("target")
            .width(PICKER_WIDTH)
            .selected_text(selected_text)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(virtual_mic, VIRTUAL_MIC_LABEL)
                    .on_hover_text(VIRTUAL_MIC_HINT)
                    .clicked()
                {
                    actions.push(Action::SelectVirtualMic);
                }
                let no_app = !virtual_mic && selected.is_none();
                if ui.selectable_label(no_app, "None").clicked() {
                    actions.push(Action::SelectTarget(None));
                }
                for app in state.targets.apps() {
                    let is_selected = !virtual_mic && selected == Some(app.node_id);
                    if ui.selectable_label(is_selected, label(app)).clicked() {
                        actions.push(Action::SelectTarget(Some(app.node_id)));
                    }
                }
                if state.targets.apps().is_empty() {
                    ui.weak(NO_APPS_HINT);
                }
            });
        let hint = if virtual_mic {
            microphone_hint(state)
        } else {
            NO_APPS_HINT.to_owned()
        };
        combo.response.labelled_by(caption.id).on_hover_text(hint);
        if !virtual_mic
            && ui
                .button("⟳")
                .on_hover_text("Link to the remembered app again")
                .clicked()
        {
            actions.push(Action::RefreshTargets);
        }
    });
}

/// What the virtual microphone is, and which real microphone it carries besides the sounds.
fn microphone_hint(state: &AppState) -> String {
    let microphone = match state.targets.microphone() {
        #[cfg(target_os = "macos")]
        Some(microphone) => format!("Only the 🎤 Virtual microphone entry mixes in {microphone}."),
        #[cfg(not(target_os = "macos"))]
        Some(microphone) => format!("It mixes in {microphone} while an app records it."),
        None => "No microphone found to mix in.".to_owned(),
    };
    format!("{VIRTUAL_MIC_HINT}\n{microphone}")
}
