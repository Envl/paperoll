use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, FocusHandle, Global,
    InteractiveElement as _, IntoElement, Keystroke, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, WindowBounds,
    WindowOptions, actions, div, px, size,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Root, Selectable as _, Sizable as _, StyledExt as _,
    TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};

use crate::shortcuts::{COMMANDS, Shortcut, Shortcuts};

actions!(paperoll_app, [OpenSettings, CloseSettings]);

struct SettingsWindow(AnyWindowHandle);

impl Global for SettingsWindow {}

pub fn open(cx: &mut App) {
    if let Some(handle) = cx.try_global::<SettingsWindow>().map(|settings| settings.0)
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }

    let bounds = Bounds::centered(None, size(px(500.), px(566.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(380.), px(340.))),
        ..TitleBar::window_options()
    };
    match cx.open_window(options, |window, cx| {
        window.set_window_title("Settings");
        let settings = cx.new(|cx| Settings::new(window, cx));
        cx.new(|cx| Root::new(settings, window, cx))
    }) {
        Ok(window) => cx.set_global(SettingsWindow(window.into())),
        Err(error) => eprintln!("Couldn’t open Settings: {error}"),
    }
}

struct Settings {
    focus: FocusHandle,
    recording: Option<Shortcut>,
    captured_key: Option<String>,
    error: Option<String>,
    _key_recorder: Subscription,
}

impl Settings {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let initial_focus = focus.clone();
        window.defer(cx, move |window, cx| initial_focus.focus(window, cx));
        let window_id = window.window_handle().window_id();
        let settings = cx.weak_entity();
        let key_recorder = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() == window_id {
                let _ = settings.update(cx, |settings, cx| {
                    settings.on_keystroke(&event.keystroke, cx)
                });
            }
        });
        cx.observe_window_appearance(window, |_, window, cx| {
            crate::app_theme::sync_with_system(Some(window), cx);
            cx.notify();
        })
        .detach();
        cx.observe_window_activation(window, |this, window, _| {
            if !window.is_window_active() {
                this.captured_key = None;
            }
        })
        .detach();
        cx.observe_global::<Shortcuts>(|_, cx| cx.notify()).detach();

        Self {
            focus,
            recording: None,
            captured_key: None,
            error: None,
            _key_recorder: key_recorder,
        }
    }

    fn on_keystroke(&mut self, key: &Keystroke, cx: &mut Context<Self>) {
        if self.captured_key.as_deref() == Some(&key.key) {
            cx.stop_propagation();
            return;
        }
        let Some(shortcut) = self.recording else {
            return;
        };
        cx.stop_propagation();
        if key.key == "escape" && key.modifiers == gpui::Modifiers::none() {
            self.recording = None;
            self.captured_key = Some(key.key.clone());
            self.error = None;
        } else {
            self.error = match Shortcuts::record(shortcut, key, cx) {
                Ok(()) => {
                    self.recording = None;
                    self.captured_key = Some(key.key.clone());
                    None
                }
                Err(error) => Some(error),
            };
        }
        cx.notify();
    }

    fn render_shortcut(&self, shortcut: Shortcut, cx: &mut Context<Self>) -> gpui::Div {
        let recording = self
            .recording
            .is_some_and(|selected| selected.id == shortcut.id);
        let hint = shortcut.hint(cx);
        let button_label = if recording {
            "Press keys…".into()
        } else {
            hint.clone()
        };
        let accessibility_label = if recording {
            format!("Recording {}. Press Escape to cancel", shortcut.label)
        } else {
            format!("Change {} shortcut, {hint}", shortcut.label)
        };
        let reset = cx.global::<Shortcuts>().is_custom(shortcut).then(|| {
            Button::new(format!("reset-{}", shortcut.id))
                .small()
                .ghost()
                .label("Reset")
                .accessibility_label(format!("Reset {} shortcut", shortcut.label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.recording = None;
                    this.error = Shortcuts::reset(shortcut, cx).err();
                    cx.notify();
                }))
        });

        h_flex()
            .h_9()
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().child(shortcut.label))
            .child(
                Button::new(format!("shortcut-{}", shortcut.id))
                    .small()
                    .outline()
                    .w(px(124.))
                    .label(button_label)
                    .selected(recording)
                    .accessibility_label(accessibility_label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.recording = (!recording).then_some(shortcut);
                        this.error = None;
                        cx.notify();
                    })),
            )
            .child(h_flex().w(px(55.)).justify_end().children(reset))
    }
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = cx.global::<Shortcuts>();
        let can_reset = settings.can_reset();
        let error = self
            .error
            .as_ref()
            .or(settings.load_error.as_ref())
            .cloned();
        let rows: Vec<_> = COMMANDS
            .iter()
            .map(|&shortcut| self.render_shortcut(shortcut, cx))
            .collect();

        v_flex()
            .key_context("PaperollSettings")
            .track_focus(&self.focus)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, _| {
                if this.captured_key.as_deref() == Some(&event.keystroke.key) {
                    this.captured_key = None;
                }
            }))
            .on_action(|_: &CloseSettings, window, _| window.remove_window())
            .child(
                TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().w_full().text_center().text_sm().child("Settings")),
            )
            .child(
                div()
                    .px_5()
                    .py_3()
                    .flex_none()
                    .font_semibold()
                    .child("Keyboard Shortcuts"),
            )
            .child(
                div()
                    .id("shortcut-rows")
                    .flex_1()
                    .min_h_0()
                    .px_5()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .text_sm()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .children(rows),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_3()
                    .px_5()
                    .py_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .children(error),
                    )
                    .child(
                        Button::new("reset-all-shortcuts")
                            .small()
                            .label("Reset All Shortcuts")
                            .outline()
                            .disabled(!can_reset)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recording = None;
                                this.error = Shortcuts::reset_all(cx).err();
                                cx.notify();
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        shortcuts::{NEW_ROLL, Quit},
        workspace::NewRoll,
    };
    use gpui::TestAppContext;
    use std::{cell::Cell, fs, rc::Rc};

    #[gpui::test]
    fn recording_intercepts_actions_and_applies_saved_shortcuts(cx: &mut TestAppContext) {
        let folder =
            std::env::temp_dir().join(format!("paperoll-shortcuts-{}", uuid::Uuid::new_v4()));
        let path = folder.join("shortcuts.json");
        let quit_requested = Rc::new(Cell::new(false));
        let (window, recorder) = cx.update(|cx| {
            gpui_component::init(cx);
            Shortcuts::init_at(path.clone(), cx);
            let quit_requested = quit_requested.clone();
            cx.on_action(move |_: &Quit, _| quit_requested.set(true));
            open(cx);
            let handle = cx.global::<SettingsWindow>().0;
            open(cx);
            assert_eq!(
                handle.window_id(),
                cx.global::<SettingsWindow>().0.window_id()
            );
            let recorder = handle
                .downcast::<Root>()
                .unwrap()
                .update(cx, |root, _, _| {
                    root.view().clone().downcast::<Settings>().unwrap()
                })
                .unwrap();
            (handle, recorder)
        });

        cx.update(|cx| {
            recorder.update(cx, |this, _| this.recording = Some(NEW_ROLL));
            window
                .update(cx, |_, window, cx| {
                    window.dispatch_keystroke(Keystroke::parse("secondary-q").unwrap(), cx);
                })
                .unwrap();
            assert!(!quit_requested.get());
            assert_eq!(
                recorder.read(cx).error.as_deref(),
                Some("Already used by Quit Paperoll")
            );
            assert!(!path.exists());

            window
                .update(cx, |_, window, cx| {
                    window.dispatch_keystroke(Keystroke::parse("f8").unwrap(), cx);
                })
                .unwrap();
            assert!(recorder.read(cx).recording.is_none());
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved[NEW_ROLL.id], "f8");
            let keys = |cx: &App| {
                cx.key_bindings()
                    .borrow()
                    .bindings_for_action(&NewRoll)
                    .map(|binding| binding.keystrokes()[0].unparse())
                    .collect::<Vec<_>>()
            };
            assert_eq!(keys(cx), ["f8"]);
            Shortcuts::reset(NEW_ROLL, cx).unwrap();
            assert_eq!(
                keys(cx),
                [Keystroke::parse("secondary-t").unwrap().unparse()]
            );
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(saved, serde_json::json!({}));
        });

        fs::remove_dir_all(folder).unwrap();
    }
}
