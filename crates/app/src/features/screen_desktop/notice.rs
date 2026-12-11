//! The notice that desktop control is on: a notification in the main
//! window, like the one for a closed tab, that stays while the grant lasts
//! and shows the minutes left, the yolo switch and Stop. Outside the
//! window, the panic shortcut stops control.

use gentle_core::screen_desktop::{End, minutes_left};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;

use super::DesktopControl;
use crate::shared::{button::ActionButton, language, ui};

/// The id that keeps one notice and lets it be taken down.
struct DesktopNotice;

/// Show the notice in `window` (the same id replaces an earlier one).
pub(super) fn show(window: &mut Window, cx: &mut App) {
    let notice = Notification::warning("")
        .id::<DesktopNotice>()
        .autohide(false)
        .content(|_, _, cx| row(cx))
        // Closed by hand while the grant lasts: it comes back, so control
        // never runs unseen.
        .on_close(|window, cx| {
            window.defer(cx, |window, cx| {
                let control = cx.global::<DesktopControl>();
                if control.session.is_active(control.now_ms()) {
                    show(window, cx);
                }
            });
        });
    window.push_notification(notice, cx);
}

/// Take the notice down. Deferred: Stop asks for it from inside the
/// notice's own update, where removing it fails.
pub(super) fn hide(cx: &mut App) {
    if let Some(handle) = cx.global::<DesktopControl>().window {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                window.remove_notification::<DesktopNotice>(cx);
            });
        });
    }
}

fn row(cx: &mut App) -> AnyElement {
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
    let text =
        language::text(cx, "screen_desktop.notice.text").replace("{minutes}", &minutes.to_string());
    let yolo_button = match yolo {
        Some(left) => ActionButton::new("desktop-yolo")
            .ghost()
            .xsmall()
            .label(
                language::text(cx, "screen_desktop.notice.yolo_on")
                    .replace("{minutes}", &left.to_string()),
            )
            .on_click(|_, _, cx| super::set_yolo(false, cx)),
        None => ActionButton::new("desktop-yolo")
            .ghost()
            .xsmall()
            .label(language::text(cx, "screen_desktop.notice.yolo_off"))
            .on_click(|_, _, cx| super::set_yolo(true, cx)),
    };
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_sm().child(text))
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap_2()
                .child(yolo_button)
                .child(
                    ActionButton::new("desktop-stop")
                        .danger()
                        .xsmall()
                        .label(language::text(cx, "screen_desktop.notice.stop"))
                        .on_click(|_, _, cx| super::end(End::Stopped, cx)),
                ),
        )
        .child(ui::each_second())
        .into_any_element()
}
