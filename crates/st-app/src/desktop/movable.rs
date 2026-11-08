//! Movable dialogs: the kit's dialog sits centred and has no drag of its own, so the title bar becomes the handle and
//! the frame is shifted by the dragged distance (a relative offset on the dialog's own style). A dialog starts centred
//! each time it opens and cannot be dragged out of the window.

use gpui_kit::component::dialog::Dialog;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone, Copy, Default)]
struct Inner {
    x: f32,
    y: f32,
    /// A drag in progress: the mouse position and the offset when it began.
    grab: Option<(f32, f32, f32, f32)>,
}

/// Where one dialog has been dragged to; shared between the title bar and the dialog builder.
#[derive(Clone, Default)]
pub(crate) struct DragPos(Rc<Cell<Inner>>);

impl DragPos {
    fn offset(&self) -> (f32, f32) {
        let i = self.0.get();
        (i.x, i.y)
    }

    fn dragging(&self) -> bool {
        self.0.get().grab.is_some()
    }

    fn begin(&self, mouse: Point<Pixels>) {
        let mut i = self.0.get();
        i.grab = Some((mouse.x.into(), mouse.y.into(), i.x, i.y));
        self.0.set(i);
    }

    /// Follow the mouse, keeping the title bar inside the window.
    fn drag_to(&self, mouse: Point<Pixels>, view: Size<Pixels>) {
        let mut i = self.0.get();
        let Some((mx, my, x0, y0)) = i.grab else { return };
        let (vw, vh): (f32, f32) = (view.width.into(), view.height.into());
        let (mouse_x, mouse_y): (f32, f32) = (mouse.x.into(), mouse.y.into());
        i.x = (x0 + mouse_x - mx).clamp(-(vw / 2.0 - 40.0), vw / 2.0 - 40.0);
        let top = vh / 10.0; // a dialog's default distance from the top edge
        i.y = (y0 + mouse_y - my).clamp(-top, (vh - top - 50.0).max(-top));
        self.0.set(i);
    }

    fn end(&self) {
        let mut i = self.0.get();
        i.grab = None;
        self.0.set(i);
    }
}

/// The title bar: pressing it starts a drag; while dragging, window-wide mouse listeners follow the pointer even when
/// it leaves the bar (they are registered while painting, so each frame of a drag registers them again).
fn handle(title: SharedString, pos: DragPos) -> impl IntoElement {
    let (down, paint) = (pos.clone(), pos);
    div()
        .id("dialog-handle")
        .w_full()
        .cursor_move()
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            down.begin(ev.position);
            window.refresh();
            cx.stop_propagation();
        })
        .child(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    if paint.dragging() {
                        let moving = paint.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, _| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            if ev.pressed_button != Some(MouseButton::Left) {
                                moving.end();
                            } else {
                                moving.drag_to(ev.position, window.viewport_size());
                            }
                            window.refresh();
                        });
                        let done = paint.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, window, _| {
                            if phase == DispatchPhase::Bubble {
                                done.end();
                                window.refresh();
                            }
                        });
                    }
                },
            )
            .absolute()
            .size_0(),
        )
        .child(title)
}

/// Give a dialog its draggable title and its border, and apply the position it has been dragged to.
pub(crate) fn movable(dialog: Dialog, title: impl Into<SharedString>, pos: &DragPos, cx: &App) -> Dialog {
    let (x, y) = pos.offset();
    // a two-pixel line in the theme's accent colour, so the card stands out from the window behind it
    let line = st_ui::tokens(cx).accent;
    dialog.title(handle(title.into(), pos.clone())).relative().left(px(x)).top(px(y)).border_2().border_color(line)
}

#[cfg(test)]
include!("movable.tests.rs");
