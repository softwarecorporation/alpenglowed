//! Protocol handlers.
//!
//! Milestone 0 is the minimum a real client needs: compositor, shm,
//! xdg-shell with working popups, seat, output, and the data device.
//! Popups matter more than they look — an empty `new_popup` means no menus
//! and no dropdowns in any application.

use smithay::{
    delegate_compositor, delegate_data_device, delegate_layer_shell, delegate_output,
    delegate_seat, delegate_shm, delegate_xdg_shell,
    desktop::{
        find_popup_root_surface, layer_map_for_output, LayerSurface as DesktopLayerSurface,
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, Window,
    },
    input::{pointer::Focus, Seat, SeatHandler, SeatState},
    output::Output,
    reexports::wayland_server::{
        protocol::{wl_buffer, wl_output::WlOutput, wl_seat, wl_surface::WlSurface},
        Client, Resource,
    },
    utils::Serial,
    wayland::{
        buffer::BufferHandler,
        compositor::{
            get_parent, is_sync_subsurface, CompositorClientState, CompositorHandler,
            CompositorState,
        },
        selection::data_device::{
            set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
            ServerDndGrabHandler,
        },
        selection::SelectionHandler,
        shell::{
            wlr_layer::{
                Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData, WlrLayerShellHandler,
                WlrLayerShellState,
            },
            xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState},
        },
        shm::{ShmHandler, ShmState},
    },
};

use crate::state::{surface_mapped, Alpenglowed, ClientState, SurfaceMapping};

impl Alpenglowed {
    fn commit_layer(&self, surface: &WlSurface, mapped: bool) -> Option<bool> {
        let (output, layer) = self
            .layers
            .iter()
            .find(|(_, l)| l.wl_surface() == surface)?;
        let role = layer.layer_surface();
        let mapping = layer.user_data().get_or_insert(SurfaceMapping::default);
        let was_in_map = mapping.participates();
        let mut map = layer_map_for_output(output);
        let previous = map.non_exclusive_zone();

        if !was_in_map {
            // A remapping client first commits without a buffer and waits for a
            // configure. Use the current output geometry, but don't keep its zone yet.
            if !mapped && !role.has_pending_changes() {
                return Some(false);
            }
            if let Err(err) = map.map_layer(layer) {
                tracing::warn!("could not remap layer: {err}");
                return Some(false);
            }
        }

        let detached = mapping.commit(mapped) && !mapped;
        if detached {
            // Smithay resets the initial configure flag on role destruction only.
            smithay::wayland::compositor::with_states(surface, |states| {
                if let Some(data) = states.data_map.get::<LayerSurfaceData>() {
                    data.lock().unwrap().initial_configure_sent = false;
                }
            });
        } else if was_in_map {
            map.arrange();
        }
        let configured = !detached && role.send_pending_configure().is_some();
        if !mapping.participates() {
            map.unmap_layer(layer);
        }
        Some(configured || previous != map.non_exclusive_zone())
    }

    fn repair_keyboard_focus(&mut self) {
        if self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .is_some_and(|focus| !self.can_focus_surface(&focus))
        {
            self.sync_keyboard_focus(false);
        }
    }
}

impl CompositorHandler for Alpenglowed {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        let mapped = surface_mapped(surface);

        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some((id, window)) = self
                .windows
                .iter()
                .find(|(_, w)| w.toplevel().is_some_and(|t| t.wl_surface() == &root))
            {
                window.on_commit();
                // Child commits update the bounding box, not the toplevel's mapping.
                if surface == &root && SurfaceMapping::for_window(window).commit(mapped) {
                    // A new toplevel is selected before it commits its first buffer.
                    let focus = (mapped && *id == self.focused_index).then_some(*id);
                    self.relayout_with_focus(focus);
                }
            }
        }

        // Arrange any layer surface on commit and send initial configure if needed.
        if let Some(needs_layout) = self.commit_layer(surface, mapped) {
            if needs_layout {
                self.relayout();
            } else {
                // Mapping, unmapping and interactivity changes need not resize the workarea.
                self.sync_keyboard_focus(false);
                self.refresh_pointer_focus();
            }
        } else if !mapped {
            // A popup or desynchronized child can unmap without a layer commit.
            self.repair_keyboard_focus();
        }

        // A newly mapped toplevel has to be told a size before it will draw.
        let found_window = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .map(|t| t.wl_surface() == surface)
                    .unwrap_or(false)
            })
            .cloned();
        if let Some(window) = found_window {
            let initial_configure_sent =
                smithay::wayland::compositor::with_states(surface, |states| {
                    states
                        .data_map
                        .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                        .map(|d| d.lock().unwrap().initial_configure_sent)
                        .unwrap_or(true)
                });
            if !initial_configure_sent {
                if let Some(toplevel) = window.toplevel() {
                    toplevel.send_configure();
                }
            }
        }

        self.popups.commit(surface);
        self.queue_redraw();
    }

    fn destroyed(&mut self, _surface: &WlSurface) {
        // A focused subsurface can disappear without destroying its layer role.
        self.repair_keyboard_focus();
    }
}

use smithay::backend::renderer::utils::on_commit_buffer_handler;

impl BufferHandler for Alpenglowed {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Alpenglowed {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl WlrLayerShellHandler for Alpenglowed {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let output = wl_output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.space.outputs().next().cloned());
        if let Some(output) = output {
            let desktop_layer = DesktopLayerSurface::new(surface, namespace);
            let result = layer_map_for_output(&output).map_layer(&desktop_layer);
            match result {
                Ok(()) => self.layers.push((output, desktop_layer)),
                Err(err) => tracing::warn!("could not map layer: {err}"),
            }
        }
        self.relayout();
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        if let Some(index) = self
            .layers
            .iter()
            .position(|(_, layer)| layer.layer_surface() == &surface)
        {
            let (output, layer) = self.layers.swap_remove(index);
            layer_map_for_output(&output).unmap_layer(&layer);
        }
        self.relayout();
    }
}

impl XdgShellHandler for Alpenglowed {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let (_, _, ww, wh) = self.output_workarea();
        let w = (ww * 3 / 4).max(320);
        let h = (wh * 3 / 4).max(240);
        surface.with_pending_state(|state| {
            state.size = Some((w, h).into());
        });
        surface.send_configure();

        let window = Window::new_wayland_window(surface);
        let n = self.windows.len() as i32;
        let loc = (40 + n * 32, 40 + n * 32);
        let id = self.next_window_id;
        self.next_window_id += 1;
        self.windows.push((id, window.clone()));
        self.space.map_element(window, loc, true);
        self.relayout_with_focus(Some(id));
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!("untracked popup: {err}");
        }
        self.queue_redraw();
    }

    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.popups.cleanup();
        self.repair_keyboard_focus();
        self.queue_redraw();
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        // Smithay checks popup nesting, but does not check who received the press.
        // A submenu may reuse its parent's serial while that client retains focus.
        let client = surface.wl_surface().id();
        if Seat::<Self>::from_resource(&seat).as_ref() != Some(&self.seat)
            || !self.last_press.as_ref().is_some_and(|(press, target)| {
                *press == serial && target.is_alive() && target.id().same_client_as(&client)
            })
            || !self
                .seat
                .get_keyboard()
                .and_then(|keyboard| keyboard.current_focus())
                .is_some_and(|focus| focus.id().same_client_as(&client))
        {
            surface.send_popup_done();
            return;
        }
        let popup = PopupKind::Xdg(surface.clone());
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        if !self.can_focus_surface(&root) {
            surface.send_popup_done();
            return;
        }
        match self.popups.grab_popup(root, popup, &self.seat, serial) {
            Ok(grab) => {
                if let Some(keyboard) = self.seat.get_keyboard() {
                    keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
                }
                if let Some(pointer) = self.seat.get_pointer() {
                    pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
                }
            }
            Err(err) => tracing::debug!("popup grab refused: {err:?}"),
        }
        self.queue_redraw();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let window = self
            .windows
            .iter()
            .find(|(_, w)| w.toplevel() == Some(&surface))
            .map(|(_, w)| w.clone());
        if let Some(window) = window {
            self.space.unmap_elem(&window);
            self.windows.retain(|(_, win)| win != &window);
            self.fullscreen_restore.retain(|(win, _)| win != &window);
        }
        self.relayout();
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        self.interrupt_snap_for_toplevel(&surface);
        self.set_fullscreen(
            &surface,
            true,
            output.as_ref().and_then(Output::from_resource),
        );
        self.relayout();
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.interrupt_snap_for_toplevel(&surface);
        self.set_fullscreen(&surface, false, None);
        self.relayout();
    }
}

impl SeatHandler for Alpenglowed {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        _image: smithay::input::pointer::CursorImageStatus,
    ) {
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        set_data_device_focus(
            &self.display_handle,
            seat,
            focused.and_then(Resource::client),
        );
        self.last_press = self.last_press.take().filter(|(_, target)| {
            focused.is_some_and(|focus| target.id().same_client_as(&focus.id()))
        });
        let Some(surface) = focused else {
            return;
        };
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if let Some((id, window)) = self
            .windows
            .iter()
            .find(|(_, w)| {
                w.toplevel()
                    .map(|t| t.wl_surface() == &root)
                    .unwrap_or(false)
            })
            .cloned()
        {
            self.focused_index = id;
            self.space.raise_element(&window, true);
            self.queue_redraw();
        }
    }
}

impl smithay::wayland::output::OutputHandler for Alpenglowed {}

impl SelectionHandler for Alpenglowed {
    type SelectionUserData = ();
}

impl DataDeviceHandler for Alpenglowed {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for Alpenglowed {}
impl ServerDndGrabHandler for Alpenglowed {}

delegate_compositor!(Alpenglowed);
delegate_shm!(Alpenglowed);
delegate_xdg_shell!(Alpenglowed);
delegate_layer_shell!(Alpenglowed);
delegate_seat!(Alpenglowed);
delegate_output!(Alpenglowed);
delegate_data_device!(Alpenglowed);
