//! The indicator on X11 and XWayland. GPUI makes a pop-up an
//! override-redirect window: the window manager never manages, stacks or
//! focuses it. So it is passive by an empty input shape (the pointer goes to
//! whatever is below), and kept above by watching the root window's stacking.

use std::time::Duration;

use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{
    self, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, EventMask, MapState,
    StackMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;

/// How long after restacking the watcher lets other windows settle, so two
/// programs that both insist on being on top can't spin each other.
const SETTLE: Duration = Duration::from_millis(100);

fn x(error: impl std::fmt::Display) -> String {
    format!("X11: {error}")
}

/// Make `window`, just opened as a pop-up, click-through and above the other
/// windows, for as long as it lives. The input shape is emptied first, so
/// even a later `Err` leaves nothing that takes the pointer.
pub(crate) fn prepare(window: &Window) -> Result<(), String> {
    // GPUI's own `Window::window_handle` shadows the trait's.
    let id = match HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Xcb(handle)) => handle.window.get(),
        Ok(RawWindowHandle::Xlib(handle)) => handle.window as u32,
        _ => {
            return Err(
                "the desktop indicator needs X11 or XWayland, and this window is on Wayland".into(),
            );
        }
    };
    let (conn, screen) = x11rb::connect(None).map_err(x)?;
    let root = conn.setup().roots[screen].root;
    // The window must be on the display this connection reaches.
    let geometry = conn
        .get_geometry(id)
        .map_err(x)?
        .reply()
        .map_err(|_| "the window isn't on the X display `DISPLAY` names".to_string())?;
    conn.shape_query_version()
        .map_err(x)?
        .reply()
        .map_err(|_| {
            "the X server has no Shape extension, so the window can't be click-through".to_string()
        })?;
    // An empty input region: no pointer event reaches this window.
    conn.shape_rectangles(
        SO::SET,
        SK::INPUT,
        xproto::ClipOrdering::UNSORTED,
        id,
        0,
        0,
        &[],
    )
    .map_err(x)?
    .check()
    .map_err(x)?;
    if !is_overlay(&conn, id) {
        return Err("the X server didn't make the window click-through".into());
    }
    if geometry.depth != 32 || !composited(&conn, screen) {
        return Err(
            "the desktop indicator needs a compositor: without one its window isn't transparent"
                .into(),
        );
    }
    keep_on_top(root, id)
}

/// Whether a compositing manager draws this screen (ICCCM's selection), or
/// the server is XWayland, whose windows a Wayland compositor always blends.
fn composited(conn: &RustConnection, screen: usize) -> bool {
    let selection = format!("_NET_WM_CM_S{screen}");
    let owned = conn
        .intern_atom(false, selection.as_bytes())
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .and_then(|atom| conn.get_selection_owner(atom.atom).ok()?.reply().ok())
        .is_some_and(|owner| owner.owner != x11rb::NONE);
    owned
        || conn
            .query_extension(b"XWAYLAND")
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|extension| extension.present)
}

/// A shown override-redirect window with an empty input region: no window
/// manager can focus it and no pointer event can reach it, whoever made it.
pub(crate) fn is_overlay(conn: &RustConnection, window: xproto::Window) -> bool {
    let shown = conn
        .get_window_attributes(window)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|attributes| {
            attributes.override_redirect && attributes.map_state == MapState::VIEWABLE
        });
    shown
        && conn
            .shape_get_rectangles(window, SK::INPUT)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|shape| shape.rectangles.is_empty())
}

/// Raise `window` above every window that is not itself an overlay each time
/// the root's stacking changes, until it is destroyed. Override-redirect
/// windows are stacked by whoever last raised one, so a window manager
/// raising an app would otherwise cover it.
fn keep_on_top(root: xproto::Window, window: xproto::Window) -> Result<(), String> {
    // A connection of its own: events are read on a thread.
    let (conn, _) = x11rb::connect(None).map_err(x)?;
    conn.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
    )
    .map_err(x)?;
    conn.change_window_attributes(
        window,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
    )
    .map_err(x)?
    .check()
    .map_err(x)?;
    // Where it is now.
    restack(&conn, root, window).ok_or("the desktop indicator's window disappeared")?;
    std::thread::Builder::new()
        .name("desktop-indicator-stack".into())
        .spawn(move || {
            while let Ok(event) = conn.wait_for_event() {
                let mut gone = matches!(event, Event::DestroyNotify(e) if e.window == window);
                // Changes come in bursts; one look covers them all.
                while let Ok(Some(event)) = conn.poll_for_event() {
                    gone |= matches!(event, Event::DestroyNotify(e) if e.window == window);
                }
                if gone {
                    return;
                }
                match restack(&conn, root, window) {
                    Some(true) => std::thread::sleep(SETTLE),
                    Some(false) => {}
                    None => return,
                }
            }
        })
        .map_err(x)?;
    Ok(())
}

/// Put `window` on top of the root's children if a window that isn't an
/// overlay is above it. `Some(raised)`, or `None` when it is gone.
fn restack(conn: &RustConnection, root: xproto::Window, window: xproto::Window) -> Option<bool> {
    // Bottom to top.
    let children = conn.query_tree(root).ok()?.reply().ok()?.children;
    let at = children.iter().position(|child| *child == window)?;
    let covered = children[at + 1..].iter().any(|above| {
        conn.get_window_attributes(*above)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|attributes| {
                attributes.map_state == MapState::VIEWABLE
                    && attributes.class != WindowClass::INPUT_ONLY
            })
            && !is_overlay(conn, *above)
    });
    if covered {
        conn.configure_window(
            window,
            &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
        )
        .ok()?;
        conn.flush().ok()?;
    }
    Some(covered)
}
