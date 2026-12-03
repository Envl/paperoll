mod app_theme;
mod detection;
mod formatting;
mod jsonl_highlighter;
mod model;
mod persistence;
mod settings;
mod shortcuts;
mod tab_drag;
mod updater;
#[cfg(target_os = "macos")]
mod window_drag;
mod workspace;

use std::time::Duration;

use gpui::{App, AppContext as _, Bounds, WindowBounds, WindowKind, WindowOptions, px, size};
use gpui_component::Root;
use gpui_component_assets::Assets;
use workspace::Paperoll;

fn main() {
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            app_theme::sync_with_system(None, cx);

            cx.on_action(|_: &shortcuts::Quit, cx| cx.quit());
            cx.on_action(|_: &settings::OpenSettings, cx| cx.defer(settings::open));
            shortcuts::Shortcuts::init(cx);

            open_main_window(cx);
        });
}

fn open_main_window(cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(980.), px(760.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(560.), px(420.))),
        inactive_frame_interval: Some(Duration::from_millis(500)),
        kind: WindowKind::Normal,
        ..gpui_component::TitleBar::window_options()
    };

    cx.spawn(async move |cx| {
        let window = cx
            .open_window(options, |window, cx| {
                let paperoll = cx.new(|cx| Paperoll::new(window, cx));
                cx.new(|cx| Root::new(paperoll, window, cx))
            })
            .expect("failed to open Paperoll window");

        window.update(cx, |_, window, cx| {
            window.set_window_title("Paperoll");
            cx.activate(true);
            window.activate_window();
        })?;

        Ok::<_, anyhow::Error>(())
    })
    .detach();
}
