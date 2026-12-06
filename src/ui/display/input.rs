use super::DisplayView;
use crate::display::frame::{Cursor, SpiceCursor};
use crate::display::vnc;
use gpui_kit::{prelude::*, *};
use std::sync::Arc;

impl DisplayView {
    /// Guest framebuffer coordinates for a logical window position, letterboxing included.
    pub(super) fn guest_point(&self, position: Point<Pixels>) -> Option<(u16, u16)> {
        let viewport = self.viewport()?;
        let result = viewport.guest_point(f32::from(position.x), f32::from(position.y));
        if std::env::var_os("HYDROXL_DEBUG_POINTER").is_some() {
            eprintln!(
                "pointer {position:?} bounds {:?} fitted {viewport:?} -> guest {result:?}",
                self.bounds.get()
            );
        }
        Some(result)
    }

    pub(super) fn send_pointer(&mut self, position: Point<Pixels>) {
        if !self.input.locked() {
            self.pointer = Some(position);
        }
        if !self.captured {
            return;
        }
        if let (Some((x, y)), Some(s)) = (self.guest_point(position), &self.session) {
            if self.input.locked() {
                s.relative_pointer(0, 0, self.buttons);
            } else {
                s.pointer(x, y, self.buttons);
            }
        }
    }

    pub(super) fn move_relative_cursor(&mut self, dx: i32, dy: i32) {
        let (Some(pointer), Some(viewport)) = (self.pointer, self.viewport()) else {
            return;
        };
        let (x, y) = viewport.move_pointer(f32::from(pointer.x), f32::from(pointer.y), dx, dy);
        self.pointer = Some(point(px(x), px(y)));
    }

    /// Hands the guest cursor to the platform while input is captured with a free
    /// pointer. A locked pointer stays put, so that case keeps the in-window overlay.
    pub(super) fn sync_system_cursor(&mut self, window: &mut Window) {
        if self.system_cursor_unsupported {
            return;
        }
        let wanted = if self.captured
            && !self.input.locked()
            && self.spice_cursor.as_ref().is_none_or(|cursor| !cursor.relative && !cursor.hidden)
        {
            self.cursor.as_ref().zip(self.viewport())
        } else {
            None
        };
        let generation = self.cursor_generation;
        let key = wanted.as_ref().map(|(_, viewport)| (generation, viewport.scale_x.to_bits()));
        if key == self.system_cursor {
            return;
        }
        let image = wanted.map(|(shape, viewport)| gpui_kit::CursorImage {
            width: shape.width,
            height: shape.height,
            hot_x: shape.hot_x,
            hot_y: shape.hot_y,
            bgra: shape.pixels.clone(),
            scale: viewport.scale_x,
        });
        let showing = image.is_some();
        match window.set_cursor_image(image) {
            Ok(()) => self.system_cursor = key,
            Err(error) => {
                if showing {
                    eprintln!("Guest cursor as system cursor: {error}");
                    self.system_cursor_unsupported = true;
                }
                self.system_cursor = None;
            }
        }
    }

    pub(super) fn update_cursor_shape(
        &mut self,
        generation: u64,
        shape: Option<Cursor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cursor_generation = generation;
        self.cursor = shape;
        if let Some(old) = self.cursor_image.take() {
            cx.drop_image(old, Some(window));
        }
    }

    pub(super) fn update_spice_cursor(
        &mut self,
        mut cursor: SpiceCursor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shape = cursor.shape.take();
        let had_shape = self.cursor.is_some();
        if cursor.shape_generation != self.cursor_generation {
            self.update_cursor_shape(cursor.shape_generation, shape, window, cx);
        }
        self.spice_cursor = Some(cursor);
        let had_native_cursor = self.system_cursor.is_some();
        self.sync_system_cursor(window);
        let native_cursor = self.system_cursor.is_some();
        if self.captured
            && (had_shape || self.cursor.is_some())
            && (!native_cursor || !had_native_cursor)
        {
            cx.notify();
        }
    }

    /// The guest cursor scaled to the viewport, using the guest position in SPICE relative mode.
    pub(super) fn cursor_overlay(&mut self) -> Option<AnyElement> {
        if !self.captured || self.system_cursor.is_some() {
            return None;
        }
        let shape = self.cursor.as_ref()?;
        let viewport = self.viewport()?;
        let pointer = match &self.spice_cursor {
            Some(cursor) if cursor.hidden => return None,
            Some(cursor) if cursor.relative => {
                let (x, y) = cursor.position?;
                point(
                    px(viewport.x + x as f32 * viewport.scale_x),
                    px(viewport.y + y as f32 * viewport.scale_y),
                )
            }
            _ => self.pointer?,
        };
        let image = self.cursor_image.get_or_insert_with(|| {
            let bitmap =
                image::RgbaImage::from_raw(shape.width, shape.height, shape.pixels.to_vec())
                    .expect("cursor dimensions match the validated bitmap");
            Arc::new(RenderImage::new(vec![image::Frame::new(bitmap)]))
        });
        let b = self.bounds.get();
        let (sx, sy) = (viewport.scale_x, viewport.scale_y);
        let left = f32::from(pointer.x) - f32::from(b.origin.x) - shape.hot_x as f32 * sx;
        let top = f32::from(pointer.y) - f32::from(b.origin.y) - shape.hot_y as f32 * sy;
        Some(
            img(image.clone())
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(shape.width as f32 * sx))
                .h(px(shape.height as f32 * sy))
                .into_any_element(),
        )
    }

    pub(super) fn mask(button: MouseButton) -> u8 {
        match button {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 4,
            _ => 0,
        }
    }

    /// Hands keyboard and pointer back to the host, releasing anything held in the guest.
    pub(super) fn release(&mut self, window: &mut Window) {
        if self.system_cursor.take().is_some() {
            let _ = window.set_cursor_image(None);
        }
        self.input.release(window);
        if let Some(s) = &self.session {
            s.release_input();
        }
        self.modifiers = Modifiers::default();
        self.buttons = 0;
        self.captured = false;
    }

    /// Hands keyboard and pointer to the guest. `click` is false for hover capture.
    pub(super) fn capture(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.focus.focus(window, cx);
        self.captured = true;
        self.toolbar_revealed = false;
        self.modifiers = modifiers;
        self.pointer = Some(position);
        session.reset_pointer();
        let relative =
            session.frame().lock().unwrap_or_else(|e| e.into_inner()).absolute == Some(false);
        self.input.begin(window, relative);
        if self.spice_cursor.is_some() {
            self.sync_system_cursor(window);
        }
        for (held, key) in [
            (modifiers.shift, vnc::MODIFIERS[0]),
            (modifiers.control, vnc::MODIFIERS[1]),
            (modifiers.alt, vnc::MODIFIERS[2]),
            (modifiers.platform, vnc::MODIFIERS[3]),
        ] {
            if held {
                session.key(key, true);
            }
        }
        self.sync_clipboard(&session, true, window, cx);
        cx.notify();
    }

    /// Whether a window position is over the guest image (not the letterbox around it).
    pub(super) fn over_guest(&self, position: Point<Pixels>) -> bool {
        self.viewport().is_some_and(|viewport| viewport.bounds().contains(&position))
    }

    /// Whether moving over the guest image captures input. Needs an absolute pointer:
    /// a relative one is locked to the window and could never leave again.
    pub(super) fn hover_capture(&self) -> bool {
        !self.capture_on_click && self.absolute_pointer()
    }

    /// The guest follows the host pointer's position (a tablet), so the pointer can
    /// leave the guest image and release input in either capture mode.
    pub(super) fn absolute_pointer(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            session.frame().lock().unwrap_or_else(|e| e.into_inner()).absolute != Some(false)
        })
    }

    pub(super) fn set_capture_mode(&mut self, on_click: bool, cx: &mut Context<Self>) {
        self.capture_on_click = on_click;
        self.hover_suppressed = false;
        let _ = self.workspace.update(cx, |workspace, _| {
            workspace.preferences.capture_on_click = on_click;
            workspace.save_preferences();
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{DisplayView, vnc};
    use crate::backend::{Connection, demo_machines};
    use crate::ui::display::bind_keys;
    use gpui_kit::{
        App, AppContext, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, ModifiersChangedEvent,
        PlatformInput, Point, WeakEntity, Window, WindowOptions,
    };
    use std::time::Duration;

    #[test]
    fn tab_keys_stay_with_the_guest_until_capture_releases() {
        gpui_kit::platform::headless().with_assets(gpui_kit::assets::AllAssets).run(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            let (session, packets) = vnc::test_session();
            let machine = &demo_machines()[0];
            let (handle, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut view = DisplayView::connect(
                            Connection::Session,
                            machine.id.clone(),
                            machine,
                            WeakEntity::new_invalid(),
                            window,
                            cx,
                        );
                        view.session = Some(session);
                        view
                    })
                })
                .unwrap();
            handle
                .update(cx, |_, window, cx| {
                    let focus = view.update(cx, |view, cx| {
                        view.capture(Point::default(), Modifiers::default(), window, cx);
                        view.focus.clone()
                    });
                    packets.lock().unwrap().clear();

                    let press_key = |window: &mut Window, cx: &mut App, key| {
                        let keystroke = Keystroke::parse(key).unwrap();
                        window.dispatch_event(
                            PlatformInput::KeyDown(KeyDownEvent {
                                keystroke: keystroke.clone(),
                                is_held: false,
                                prefer_character_input: false,
                            }),
                            cx,
                        );
                        window.dispatch_event(
                            PlatformInput::KeyUp(KeyUpEvent {
                                keystroke,
                            }),
                            cx,
                        );
                    };
                    let set_modifiers = |window: &mut Window, cx: &mut App, modifiers| {
                        window.dispatch_event(
                            PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                                modifiers,
                                capslock: Default::default(),
                            }),
                            cx,
                        );
                    };
                    let tab_packets = [4, 1, 0, 0, 0, 0, 0xff, 9, 4, 0, 0, 0, 0, 0, 0xff, 9];
                    press_key(window, cx, "tab");
                    assert!(focus.is_focused(window));
                    assert_eq!(std::mem::take(&mut *packets.lock().unwrap()), tab_packets);

                    set_modifiers(window, cx, Modifiers::shift());
                    press_key(window, cx, "shift-tab");
                    set_modifiers(window, cx, Modifiers::default());
                    assert!(focus.is_focused(window));
                    assert_eq!(
                        std::mem::take(&mut *packets.lock().unwrap()),
                        [
                            [4, 1, 0, 0, 0, 0, 0xff, 0xe1].as_slice(),
                            &tab_packets,
                            &[4, 0, 0, 0, 0, 0, 0xff, 0xe1]
                        ]
                        .concat()
                    );

                    set_modifiers(
                        window,
                        cx,
                        Modifiers {
                            control: true,
                            alt: true,
                            ..Default::default()
                        },
                    );
                    set_modifiers(window, cx, Modifiers::default());
                    assert!(!view.read(cx).captured);
                    packets.lock().unwrap().clear();
                    press_key(window, cx, "tab");
                    assert!(!focus.is_focused(window));
                    let toolbar_focus = window.focused(cx);
                    press_key(window, cx, "shift-tab");
                    assert_ne!(window.focused(cx), toolbar_focus);
                    assert!(packets.lock().unwrap().is_empty());
                })
                .unwrap();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_millis(1)).await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}
