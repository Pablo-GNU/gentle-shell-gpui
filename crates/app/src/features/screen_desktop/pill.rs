//! The pill: a small window above every other while desktop control is on,
//! with the minutes left, the yolo switch and Stop. Input from
//! `gentle-screen` never reaches it: it belongs to this app, which the
//! blocklist always refuses.

use gentle_core::screen_desktop::{End, minutes_left};
use gpui_kit::*;

use super::DesktopControl;
use crate::shared::{button::ActionButton, language, ui};

pub(super) struct Pill;

impl Render for Pill {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let control = cx.global::<DesktopControl>();
        let now = control.now_ms();
        let minutes = control
            .session
            .ends_at(now)
            .map_or(0, |end| minutes_left(end, now));
        let yolo = control
            .session
            .yolo_ends_at(now)
            .map(|end| minutes_left(end, now));
        let text = language::text(cx, "screen_desktop.pill.text")
            .replace("{minutes}", &minutes.to_string());
        let yolo_button = match yolo {
            Some(left) => ActionButton::new("desktop-yolo")
                .ghost()
                .xsmall()
                .label(
                    language::text(cx, "screen_desktop.pill.yolo_on")
                        .replace("{minutes}", &left.to_string()),
                )
                .on_click(|_, _, cx| super::set_yolo(false, cx)),
            None => ActionButton::new("desktop-yolo")
                .ghost()
                .xsmall()
                .label(language::text(cx, "screen_desktop.pill.yolo_off"))
                .on_click(|_, _, cx| super::set_yolo(true, cx)),
        };
        ui::island(cx)
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .size_full()
            .child(ui::pulse(
                div().size(px(8.)).rounded_full().bg(ui::danger()),
            ))
            .child(div().flex_1().text_xs().child(text))
            .child(yolo_button)
            .child(
                ActionButton::new("desktop-stop")
                    .danger()
                    .xsmall()
                    .label(language::text(cx, "screen_desktop.pill.stop"))
                    .on_click(|_, _, cx| super::end(End::Stopped, cx)),
            )
            .child(ui::each_second())
    }
}

/// Open the pill at the bottom right of the main display, once.
pub(super) fn show(cx: &mut App) {
    if cx.global::<DesktopControl>().pill.is_some() {
        return;
    }
    let display = cx.primary_display();
    let area = display.as_ref().map_or_else(
        || Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.))),
        |d| d.visible_bounds(),
    );
    let pill = size(px(460.), px(44.));
    let origin = point(
        area.origin.x + area.size.width - pill.width - px(16.),
        area.origin.y + area.size.height - pill.height - px(16.),
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, pill))),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: display.map(|d| d.id()),
        app_id: Some("dev.gentle-shell.gpui".into()),
        ..Default::default()
    };
    if let Ok((handle, _)) = gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Pill)) {
        cx.global_mut::<DesktopControl>().pill = Some(handle);
    }
}

/// Close the pill. Deferred, because Stop asks for it from inside the
/// pill's own update, where updating the same window fails.
pub(super) fn close(cx: &mut App) {
    if let Some(handle) = cx.global_mut::<DesktopControl>().pill.take() {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }
}
