//! Native keyboard sampling for global shortcut recording.
use dock_core::models::{HotkeyBinding, HotkeyModifiers};
use dock_platform_windows::HotkeyKeyboardSample;
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HotkeyPollOutcome {
    Idle,
    Preview(String),
    Committed(HotkeyBinding),
    Rejected(&'static str),
    Cancelled,
}

#[derive(Debug, Default)]
pub(crate) struct HotkeyRecorder {
    active: bool,
    baseline_key: Option<u32>,
    last_preview: String,
}

impl HotkeyRecorder {
    pub(crate) fn start(&mut self, initial: HotkeyKeyboardSample) {
        self.active = true;
        self.baseline_key = initial.key;
        self.last_preview.clear();
    }

    pub(crate) fn stop(&mut self) {
        self.active = false;
        self.baseline_key = None;
        self.last_preview.clear();
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn poll(&mut self, sample: HotkeyKeyboardSample) -> HotkeyPollOutcome {
        if !self.active {
            return HotkeyPollOutcome::Idle;
        }
        if sample.escape {
            self.stop();
            return HotkeyPollOutcome::Cancelled;
        }

        let Some(vk) = sample.key else {
            self.baseline_key = None;
            let preview = format_modifier_preview(sample);
            if preview != self.last_preview {
                self.last_preview = preview.clone();
                return HotkeyPollOutcome::Preview(preview);
            }
            return HotkeyPollOutcome::Idle;
        };

        if self.baseline_key == Some(vk) {
            return HotkeyPollOutcome::Idle;
        }

        let candidate = HotkeyBinding {
            enabled: true,
            modifiers: HotkeyModifiers {
                ctrl: sample.ctrl,
                alt: sample.alt,
                shift: sample.shift,
                win: sample.win,
            },
            key: vk,
        };
        if candidate.is_valid() {
            self.stop();
            HotkeyPollOutcome::Committed(candidate)
        } else {
            self.baseline_key = Some(vk);
            HotkeyPollOutcome::Rejected("需配合 Ctrl / Alt / Shift / Win 修饰键，或使用 F1–F12")
        }
    }
}

fn format_modifier_preview(sample: HotkeyKeyboardSample) -> String {
    let mut parts = Vec::with_capacity(5);
    if sample.ctrl {
        parts.push("Ctrl");
    }
    if sample.alt {
        parts.push("Alt");
    }
    if sample.shift {
        parts.push("Shift");
    }
    if sample.win {
        parts.push("Win");
    }
    if parts.is_empty() {
        String::new()
    } else {
        parts.push("…");
        parts.join(" + ")
    }
}
