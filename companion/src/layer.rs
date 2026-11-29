//! Layer-shell backend (Owner ruling (c), 2026-11-28): a Slint platform that
//! draws with Slint's software renderer into a `zwlr_layer_shell_v1` surface.
//! That gives the companion form plain Slint/winit cannot: always on top
//! (layer `Top`), anchored to the output corner, and per-region
//! click-through — the surface's input region is only her figure, the
//! bloomed hexagons and the open panel; clicks anywhere else go to whatever
//! is underneath.
//!
//! This module holds no ache logic and makes no device calls; it is a
//! window, nothing more.

use std::cell::{Cell, RefCell};
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, PhysicalSize, PlatformError};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        pointer::{
            CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer,
            BTN_LEFT,
        },
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
};

use crate::region::Rect;

/// evdev KEY_ESC (linux/input-event-codes.h); wl_keyboard delivers evdev codes.
const KEY_ESC: u32 = 1;

/// State the app shares with the backend: the live input region, and a
/// flag raised when the surface loses keyboard focus (the reachable form
/// of "clicked elsewhere" once clicks elsewhere no longer reach us).
#[derive(Default)]
pub struct Shared {
    pub input_rects: RefCell<Vec<Rect>>,
    pub input_dirty: Cell<bool>,
    pub focus_lost: Cell<bool>,
}

impl Shared {
    pub fn set_input(&self, rects: Vec<Rect>) {
        if *self.input_rects.borrow() != rects {
            *self.input_rects.borrow_mut() = rects;
            self.input_dirty.set(true);
        }
    }
}

pub struct LayerPlatform {
    window: Rc<MinimalSoftwareWindow>,
    wl: RefCell<Option<(EventQueue<Wl>, Wl)>>,
}

impl LayerPlatform {
    /// Connect and bind everything a layer surface needs. Any missing piece
    /// is an error, so the caller can fall back to the plain window and say so.
    pub fn new(size: (u32, u32), shared: Rc<Shared>) -> Result<LayerPlatform, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
        let (globals, queue) =
            registry_queue_init::<Wl>(&conn).map_err(|e| format!("registry: {e}"))?;
        let qh = queue.handle();
        let compositor =
            CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor: {e}"))?;
        let layer_shell = LayerShell::bind(&globals, &qh)
            .map_err(|e| format!("compositor has no zwlr_layer_shell_v1: {e}"))?;
        let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;

        let surface = compositor.create_surface(&qh);
        let layer = layer_shell.create_layer_surface(
            &qh,
            surface,
            Layer::Top,
            Some("ache-companion"),
            None,
        );
        layer.set_anchor(Anchor::BOTTOM | Anchor::RIGHT);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        layer.set_size(size.0, size.1);
        // Start with an empty input region: nothing is live until the app
        // publishes her figure, so the first frame can never eat a click.
        let empty = Region::new(&compositor).map_err(|e| format!("wl_region: {e}"))?;
        layer.wl_surface().set_input_region(Some(empty.wl_region()));
        layer.commit();

        let pool = SlotPool::new((size.0 * size.1 * 4) as usize, &shm)
            .map_err(|e| format!("shm pool: {e}"))?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let wl = Wl {
            registry_state: RegistryState::new(&globals),
            seat_state: SeatState::new(&globals, &qh),
            output_state: OutputState::new(&globals, &qh),
            compositor,
            shm,
            pool,
            layer,
            conn: conn.clone(),
            window: window.clone(),
            shared,
            size,
            configured: false,
            frame_pending: false,
            closed: false,
            pixels: vec![PremultipliedRgbaColor::default(); (size.0 * size.1) as usize],
            pointer: None,
            keyboard: None,
        };
        Ok(LayerPlatform {
            window,
            wl: RefCell::new(Some((queue, wl))),
        })
    }
}

impl Platform for LayerPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        let (mut queue, mut wl) = self
            .wl
            .borrow_mut()
            .take()
            .ok_or_else(|| PlatformError::Other("event loop already ran".into()))?;
        self.window
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        let qh = queue.handle();
        loop {
            slint::platform::update_timers_and_animations();
            wl.apply_input_region();
            if wl.configured && !wl.frame_pending {
                wl.draw(&qh);
            }
            queue
                .flush()
                .map_err(|e| PlatformError::Other(format!("wayland flush: {e}")))?;
            if wl.closed {
                return Ok(());
            }
            let timeout = if self.window.has_active_animations() {
                Duration::from_millis(16)
            } else {
                slint::platform::duration_until_next_timer_update()
                    .unwrap_or(Duration::from_millis(100))
                    .min(Duration::from_millis(100))
            };
            wait_readable(&mut queue, timeout)?;
            queue
                .dispatch_pending(&mut wl)
                .map_err(|e| PlatformError::Other(format!("wayland dispatch: {e}")))?;
        }
    }
}

/// Block until the Wayland socket is readable or `timeout` passes, then
/// read whatever arrived into the queue.
fn wait_readable(queue: &mut EventQueue<Wl>, timeout: Duration) -> Result<(), PlatformError> {
    let Some(guard) = queue.prepare_read() else {
        return Ok(()); // events already queued; dispatch them now
    };
    let mut fds = [libc::pollfd {
        fd: guard.connection_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }];
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: `fds` is a valid array of one pollfd for the duration of the call.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), 1, ms) };
    if n > 0 && fds[0].revents & libc::POLLIN != 0 {
        guard
            .read()
            .map_err(|e| PlatformError::Other(format!("wayland read: {e}")))?;
    }
    Ok(())
}

struct Wl {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    layer: LayerSurface,
    conn: Connection,
    window: Rc<MinimalSoftwareWindow>,
    shared: Rc<Shared>,
    size: (u32, u32),
    configured: bool,
    frame_pending: bool,
    closed: bool,
    pixels: Vec<PremultipliedRgbaColor>,
    pointer: Option<ThemedPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
}

impl Wl {
    fn apply_input_region(&mut self) {
        if !self.shared.input_dirty.replace(false) {
            return;
        }
        let Ok(region) = Region::new(&self.compositor) else {
            return;
        };
        for &(x, y, w, h) in self.shared.input_rects.borrow().iter() {
            region.add(x, y, w, h);
        }
        // Double-buffered state: lands on the next commit (draw or here).
        self.layer
            .wl_surface()
            .set_input_region(Some(region.wl_region()));
        self.layer.commit();
    }

    fn draw(&mut self, qh: &QueueHandle<Wl>) {
        let (w, h) = self.size;
        let pixels = &mut self.pixels;
        let drew = self.window.draw_if_needed(|renderer| {
            renderer.render(pixels, w as usize);
        });
        if !drew {
            return;
        }
        let Ok((buffer, canvas)) =
            self.pool
                .create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888)
        else {
            self.window.request_redraw();
            return;
        };
        // wl_shm ARGB8888 is little-endian: bytes B, G, R, A, premultiplied —
        // the same premultiplication the software renderer produces.
        for (dst, src) in canvas
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(self.pixels.iter())
        {
            dst[0] = src.blue;
            dst[1] = src.green;
            dst[2] = src.red;
            dst[3] = src.alpha;
        }
        let surface = self.layer.wl_surface();
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            self.frame_pending = true;
        }
        self.layer.commit();
    }

    fn pointer_event(&mut self, event: &PointerEvent) {
        let position = LogicalPosition::new(event.position.0 as f32, event.position.1 as f32);
        let ev = match event.kind {
            PointerEventKind::Enter { .. } => {
                if let Some(p) = &self.pointer {
                    let _ = p.set_cursor(&self.conn, CursorIcon::Default);
                }
                WindowEvent::PointerMoved { position }
            }
            PointerEventKind::Leave { .. } => WindowEvent::PointerExited,
            PointerEventKind::Motion { .. } => WindowEvent::PointerMoved { position },
            PointerEventKind::Press { button, .. } => WindowEvent::PointerPressed {
                position,
                button: map_button(button),
            },
            PointerEventKind::Release { button, .. } => WindowEvent::PointerReleased {
                position,
                button: map_button(button),
            },
            PointerEventKind::Axis { .. } => return,
        };
        self.window.dispatch_event(ev);
    }
}

fn map_button(button: u32) -> PointerEventButton {
    if button == BTN_LEFT {
        PointerEventButton::Left
    } else {
        PointerEventButton::Other
    }
}

impl CompositorHandler for Wl {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
        // Named gap: buffers are scale 1; a HiDPI output upscales her.
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for Wl {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for Wl {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.closed = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let (cw, ch) = configure.new_size;
        if cw > 0 && ch > 0 && (cw, ch) != self.size {
            self.size = (cw, ch);
            self.pixels = vec![PremultipliedRgbaColor::default(); (cw * ch) as usize];
        }
        self.window
            .set_size(PhysicalSize::new(self.size.0, self.size.1));
        self.window.request_redraw();
        self.configured = true;
    }
}

impl SeatHandler for Wl {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            let cursor_surface = self.compositor.create_surface(qh);
            self.pointer = self
                .seat_state
                .get_pointer_with_theme(
                    qh,
                    &seat,
                    self.shm.wl_shm(),
                    cursor_surface,
                    ThemeSpec::default(),
                )
                .ok();
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.pointer().release();
            }
        }
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for Wl {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if &event.surface == self.layer.wl_surface() {
                self.pointer_event(event);
            }
        }
    }
}

/// Raw wl_keyboard: the companion needs exactly one key (Esc) and focus
/// changes, so no keymap/xkb machinery — evdev code 1 is Esc on every layout.
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Wl {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } if &surface == state.layer.wl_surface() => {
                state
                    .window
                    .dispatch_event(WindowEvent::WindowActiveChanged(true));
            }
            wl_keyboard::Event::Leave { surface, .. } if &surface == state.layer.wl_surface() => {
                state
                    .window
                    .dispatch_event(WindowEvent::WindowActiveChanged(false));
                state.shared.focus_lost.set(true);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(ks),
                ..
            } if key == KEY_ESC => {
                let text = Key::Escape.into();
                let ev = match ks {
                    wl_keyboard::KeyState::Pressed => WindowEvent::KeyPressed { text },
                    _ => WindowEvent::KeyReleased { text },
                };
                state.window.dispatch_event(ev);
            }
            _ => {} // keymap fd is dropped (closed) here; other keys unused
        }
    }
}

impl ShmHandler for Wl {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Wl {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(Wl);
delegate_output!(Wl);
delegate_shm!(Wl);
delegate_seat!(Wl);
delegate_pointer!(Wl);
delegate_layer!(Wl);
delegate_registry!(Wl);
