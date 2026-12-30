//! The whole compositor, in one struct.
//!
//! Split the way cosmic-comp splits it: everything protocol- and
//! desktop-related lives in `Alpenglowed`, and the backend is a separate
//! value the event loop owns. That keeps the state monomorphic instead of
//! infecting every `impl` with anvil's `<BackendData: Backend>`.

use std::{
    cell::Cell,
    path::PathBuf,
    process::{Child, Command},
    sync::Arc,
    time::Instant,
};

use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{layer_map_for_output, LayerSurface, PopupManager, Space, Window, WindowSurfaceType},
    input::{Seat, SeatState},
    output::Output,
    reexports::{
        calloop::{
            generic::Generic, ping::Ping, EventLoop, Interest, LoopSignal, Mode, PostAction,
        },
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle, Resource,
        },
    },
    utils::{IsAlive, Logical, Point, Serial, SERIAL_COUNTER},
    wayland::{
        compositor::{get_parent, CompositorClientState, CompositorState},
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::{
            wlr_layer::{KeyboardInteractivity, Layer, WlrLayerShellState},
            xdg::{ToplevelSurface, XdgShellState},
        },
        shm::ShmState,
        socket::ListeningSocketSource,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompWindowMode {
    NiriStrip,
    Tiling,
    Floating,
    Monocle,
    Stack,
    Center,
    Grid,
}

impl CompWindowMode {
    pub fn from_label(label: &str) -> Option<Self> {
        match label.trim().to_lowercase().replace('-', "_").as_str() {
            "niri" | "niri_strip" | "strip" | "scrollable" | "columns" => Some(Self::NiriStrip),
            "tiling" | "tile" | "bsp" => Some(Self::Tiling),
            "floating" | "float" | "windowing" => Some(Self::Floating),
            "monocle" | "max" => Some(Self::Monocle),
            "stack" => Some(Self::Stack),
            "center" | "centered" => Some(Self::Center),
            "grid" => Some(Self::Grid),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NiriStrip => "niri",
            Self::Tiling => "tiling",
            Self::Floating => "floating",
            Self::Monocle => "monocle",
            Self::Stack => "stack",
            Self::Center => "center",
            Self::Grid => "grid",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::NiriStrip => Self::Tiling,
            Self::Tiling => Self::Floating,
            Self::Floating => Self::Monocle,
            Self::Monocle => Self::Stack,
            Self::Stack => Self::Center,
            Self::Center => Self::Grid,
            Self::Grid => Self::NiriStrip,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompColumnWidth {
    OneThird,
    OneHalf,
    TwoThirds,
    Full,
}

impl CompColumnWidth {
    pub fn fraction(self) -> f64 {
        match self {
            Self::OneThird => 1.0 / 3.0,
            Self::OneHalf => 0.5,
            Self::TwoThirds => 2.0 / 3.0,
            Self::Full => 1.0,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::OneThird => Self::OneHalf,
            Self::OneHalf => Self::TwoThirds,
            Self::TwoThirds => Self::Full,
            Self::Full => Self::OneThird,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompNiriColumn {
    pub width: CompColumnWidth,
    // Stable compositor window IDs, not positions in Space's stacking order.
    pub window_indices: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompLayoutAction {
    SplitRow,
    SplitColumn,
    FlipAxis,
    Reset,
    NudgeLeft,
    NudgeRight,
    NudgeUp,
    NudgeDown,
    ExpandWindow,
    ContractWindow,
    FocusNext,
    FocusPrevious,
    FocusFirst,
    FocusLast,
    CloseFocused,
    ToggleFloat,
    GrowFocused,
    ShrinkFocused,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    BalancePanes,
    CenterFocused,
    SnapLeftHalf,
    SnapRightHalf,
    SnapTopHalf,
    SnapBottomHalf,
    SnapTopLeft,
    SnapTopRight,
    SnapBottomLeft,
    SnapBottomRight,
    SnapFirstThird,
    SnapCenterThird,
    SnapLastThird,
    SnapFirstTwoThirds,
    SnapLastTwoThirds,
    Maximize,
    AlmostMaximize,
    Restore,
    ReasonableSize,
    ToggleFullscreen,
    FocusColumnLeft,
    FocusColumnRight,
    MoveColumnLeft,
    MoveColumnRight,
    CycleColumnWidth,
    MaximizeColumn,
    ConsumeWindowIntoColumn,
    ExpelWindowFromColumn,
    ScrollViewportLeft,
    ScrollViewportRight,
    CycleRoomLayout,
    EnterRoomFocus,
    EnterRoomStack,
    EnterRoomColumns,
    EnterRoomGrid,
}

impl CompLayoutAction {
    fn cycles_windows(self) -> bool {
        use CompLayoutAction::*;
        matches!(self, FocusNext | FocusPrevious | FocusFirst | FocusLast)
    }

    fn requests_window_focus(self) -> bool {
        self.cycles_windows() || matches!(self, Self::FocusColumnLeft | Self::FocusColumnRight)
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label
            .trim()
            .to_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "split_row" => Some(Self::SplitRow),
            "split_column" => Some(Self::SplitColumn),
            "flip_axis" => Some(Self::FlipAxis),
            "reset" => Some(Self::Reset),
            "nudge_left" => Some(Self::NudgeLeft),
            "nudge_right" => Some(Self::NudgeRight),
            "nudge_up" => Some(Self::NudgeUp),
            "nudge_down" => Some(Self::NudgeDown),
            "expand_window" => Some(Self::ExpandWindow),
            "contract_window" => Some(Self::ContractWindow),
            "focus_next" | "next_display" => Some(Self::FocusNext),
            "focus_previous" | "previous_display" | "prev_display" => Some(Self::FocusPrevious),
            "focus_first" => Some(Self::FocusFirst),
            "focus_last" => Some(Self::FocusLast),
            "close_focused" => Some(Self::CloseFocused),
            "toggle_float" => Some(Self::ToggleFloat),
            "grow_focused" => Some(Self::GrowFocused),
            "shrink_focused" => Some(Self::ShrinkFocused),
            "move_left" => Some(Self::MoveLeft),
            "move_right" => Some(Self::MoveRight),
            "move_up" => Some(Self::MoveUp),
            "move_down" => Some(Self::MoveDown),
            "balance_panes" => Some(Self::BalancePanes),
            "center_focused" => Some(Self::CenterFocused),
            "snap_left_half" => Some(Self::SnapLeftHalf),
            "snap_right_half" => Some(Self::SnapRightHalf),
            "snap_top_half" => Some(Self::SnapTopHalf),
            "snap_bottom_half" => Some(Self::SnapBottomHalf),
            "snap_top_left" => Some(Self::SnapTopLeft),
            "snap_top_right" => Some(Self::SnapTopRight),
            "snap_bottom_left" => Some(Self::SnapBottomLeft),
            "snap_bottom_right" => Some(Self::SnapBottomRight),
            "snap_first_third" => Some(Self::SnapFirstThird),
            "snap_center_third" => Some(Self::SnapCenterThird),
            "snap_last_third" => Some(Self::SnapLastThird),
            "snap_first_two_thirds" => Some(Self::SnapFirstTwoThirds),
            "snap_last_two_thirds" => Some(Self::SnapLastTwoThirds),
            "maximize" => Some(Self::Maximize),
            "almost_maximize" => Some(Self::AlmostMaximize),
            "restore" => Some(Self::Restore),
            "reasonable_size" => Some(Self::ReasonableSize),
            "toggle_fullscreen" => Some(Self::ToggleFullscreen),
            "focus_column_left" | "column_left" => Some(Self::FocusColumnLeft),
            "focus_column_right" | "column_right" => Some(Self::FocusColumnRight),
            "move_column_left" => Some(Self::MoveColumnLeft),
            "move_column_right" => Some(Self::MoveColumnRight),
            "cycle_column_width" | "cycle_width" | "column_width" => Some(Self::CycleColumnWidth),
            "maximize_column" | "max_column" => Some(Self::MaximizeColumn),
            "consume_window_into_column" | "consume_window" | "consume" => {
                Some(Self::ConsumeWindowIntoColumn)
            }
            "expel_window_from_column" | "expel_window" | "expel" => {
                Some(Self::ExpelWindowFromColumn)
            }
            "scroll_viewport_left" | "scroll_left" => Some(Self::ScrollViewportLeft),
            "scroll_viewport_right" | "scroll_right" => Some(Self::ScrollViewportRight),
            "cycle_room_layout" | "room_next" | "switch_room" => Some(Self::CycleRoomLayout),
            "enter_room_focus" | "room_focus" => Some(Self::EnterRoomFocus),
            "enter_room_stack" | "room_stack" => Some(Self::EnterRoomStack),
            "enter_room_columns" | "room_columns" => Some(Self::EnterRoomColumns),
            "enter_room_grid" | "room_grid" => Some(Self::EnterRoomGrid),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompIpcCommand {
    SetWindowMode(CompWindowMode),
    CycleWindowMode,
    FocusWindow(usize),
    Layout(CompLayoutAction),
    DesktopAction(String),
}

pub fn parse_ipc_json(payload: &str) -> Option<CompIpcCommand> {
    let request: serde_json::Value = serde_json::from_str(payload).ok()?;
    let kind = request
        .get("type")
        .or_else(|| request.get("kind"))?
        .as_str()?;
    match kind {
        "set_window_mode" => Some(CompIpcCommand::SetWindowMode(CompWindowMode::from_label(
            request["mode"].as_str()?,
        )?)),
        "cycle_window_mode" => Some(CompIpcCommand::CycleWindowMode),
        "focus_window" => Some(CompIpcCommand::FocusWindow(
            request["id"].as_u64()?.try_into().ok()?,
        )),
        "layout" => Some(CompIpcCommand::Layout(CompLayoutAction::from_label(
            request["action"].as_str()?,
        )?)),
        "desktop_action" => Some(CompIpcCommand::DesktopAction(
            request["action"].as_str()?.to_owned(),
        )),
        _ => None,
    }
}

type Rect = (i32, i32, i32, i32);
pub type CompWindowRect = (usize, Rect);

pub fn compute_niri_strip_rects(
    workarea: Rect,
    columns: &[CompNiriColumn],
    reveal: Option<usize>,
    mut viewport_x: i32,
    gap: i32,
) -> (Vec<CompWindowRect>, i32) {
    let (wx, wy, ww, wh) = workarea;
    let gap = gap.max(0);
    let inset_x = gap.min((ww - 1).max(0) / 2);
    let inset_y = gap.min((wh - 1).max(0) / 2);
    let inner_x = wx + inset_x;
    let inner_y = wy + inset_y;
    let inner_w = (ww - inset_x * 2).max(1);
    let inner_h = (wh - inset_y * 2).max(1);

    let mut cursor_x = 0i32;
    let mut focused_span = None;
    let mut col_spans = Vec::with_capacity(columns.len());
    for (idx, col) in columns.iter().enumerate() {
        let col_w = ((inner_w as f64) * col.width.fraction()).round() as i32;
        let col_w = col_w.max(100).min(inner_w);
        if reveal.is_some_and(|id| col.window_indices.contains(&id)) {
            focused_span = Some((cursor_x, col_w));
        }
        col_spans.push((cursor_x, col_w));
        cursor_x += col_w;
        if idx + 1 < columns.len() {
            cursor_x += gap;
        }
    }
    let strip_w = cursor_x;
    if let Some((col_x, col_w)) = focused_span {
        viewport_x = viewport_x.clamp(col_x + col_w - inner_w, col_x);
    }
    viewport_x = viewport_x.clamp(0, (strip_w - inner_w).max(0));

    let mut out = Vec::new();
    for (col, (col_x, col_w)) in columns.iter().zip(col_spans) {
        if col.window_indices.is_empty() {
            continue;
        }
        let screen_x = inner_x + col_x - viewport_x;
        let k = col.window_indices.len() as i32;
        // Collapse gaps first, then share the remaining pixels across all rows.
        let row_gap = ((inner_h - 60 * k) / (k - 1).max(1)).clamp(0, gap);
        let content_h = inner_h - row_gap * (k - 1);
        let edge = |i| (content_h as f64 * i as f64 / k as f64).round() as i32;
        for (row_idx, &win_idx) in col.window_indices.iter().enumerate() {
            let top = edge(row_idx).min(content_h - 1);
            let ry = inner_y + top + row_idx as i32 * row_gap;
            let rh = (edge(row_idx + 1) - top).max(1);
            out.push((win_idx, (screen_x, ry, col_w, rh)));
        }
    }
    (out, viewport_x)
}

pub fn compute_window_rects(
    mode: CompWindowMode,
    workarea: (i32, i32, i32, i32),
    count: usize,
    master_axis_row: bool,
    master_ratio: f64,
    gap: i32,
) -> Vec<(i32, i32, i32, i32)> {
    if count == 0 {
        return Vec::new();
    }
    let (wx, wy, ww, wh) = workarea;
    let gap = gap.max(0);
    let inset = |span: i32, slots: i32| gap.min((span - slots).max(0) / 2);
    let inset_area = || {
        let dx = inset(ww, 1);
        let dy = inset(wh, 1);
        (wx + dx, wy + dy, (ww - dx * 2).max(1), (wh - dy * 2).max(1))
    };

    match mode {
        CompWindowMode::NiriStrip => {
            let cols: Vec<CompNiriColumn> = (0..count)
                .map(|i| CompNiriColumn {
                    width: CompColumnWidth::OneHalf,
                    window_indices: vec![i],
                })
                .collect();
            let (rects, _) = compute_niri_strip_rects(workarea, &cols, Some(count - 1), 0, gap);
            rects.into_iter().map(|(_, r)| r).collect()
        }
        CompWindowMode::Monocle => vec![inset_area(); count],
        CompWindowMode::Center => {
            let (inner_x, inner_y, inner_w, inner_h) = inset_area();
            let cw = ((inner_w as f64) * 0.78).round() as i32;
            let ch = ((inner_h as f64) * 0.78).round() as i32;
            let cx = inner_x + (inner_w - cw) / 2;
            let cy = inner_y + (inner_h - ch) / 2;
            (0..count).map(|_| (cx, cy, cw, ch)).collect()
        }
        CompWindowMode::Floating | CompWindowMode::Stack => {
            let (inner_x, inner_y, inner_w, inner_h) = inset_area();
            let step = if matches!(mode, CompWindowMode::Stack) {
                24
            } else {
                32
            };
            let w = (inner_w * 3 / 4).max(320).min(inner_w);
            let h = (inner_h * 3 / 4).max(240).min(inner_h);
            (0..count)
                .map(|i| {
                    let offset = (i as i32).saturating_mul(step);
                    (
                        inner_x + offset.min(inner_w - w),
                        inner_y + offset.min(inner_h - h),
                        w,
                        h,
                    )
                })
                .collect()
        }
        CompWindowMode::Grid | CompWindowMode::Tiling => {
            let horizontal = (wx, ww, 80);
            let vertical = (wy, wh, 60);
            let fit_axis = |(origin, span, minimum): (i32, i32, i32), slots: usize| {
                // Reserve a pixel per slot where possible, then shrink internal gaps
                // before giving up the preferred window size.
                let n = slots as i32;
                let inset = inset(span, n);
                let length = (span - inset * 2).max(1);
                let spare = (length - minimum.saturating_mul(n)).max(0);
                let spacing = gap.min(spare / (n - 1).max(1));
                (origin + inset, length, spacing)
            };
            let cells = |axis, slots: usize| {
                let (start, length, spacing) = fit_axis(axis, slots);
                let pixels = length - spacing * (slots as i32 - 1);
                let cell = move |i: usize| {
                    // Divide edges, not sizes, so no remainder is lost at the far edge.
                    let edge = |j: usize| (j as i64 * i64::from(pixels) / slots as i64) as i32;
                    let offset = edge(i);
                    let size = (edge(i + 1) - offset).max(1);
                    (start + offset + i as i32 * spacing, size)
                };
                ((start, length), cell)
            };

            if mode == CompWindowMode::Grid || count == 1 {
                let cols = (count as f64).sqrt().ceil() as usize;
                let (_, column) = cells(horizontal, cols);
                let (_, row) = cells(vertical, count.div_ceil(cols));
                return (0..count)
                    .map(|i| {
                        let (x, w) = column(i % cols);
                        let (y, h) = row(i / cols);
                        (x, y, w, h)
                    })
                    .collect();
            }

            // Lay out a vertical stack, transposing the axes for a horizontal one.
            let (main, cross) = if master_axis_row {
                (horizontal, vertical)
            } else {
                (vertical, horizontal)
            };
            let rect = |x, y, w, h| {
                if master_axis_row {
                    (x, y, w, h)
                } else {
                    (y, x, h, w)
                }
            };
            let (x, width, spacing) = fit_axis(main, 2);
            let ((y, height), row) = cells(cross, count - 1);
            let pixels = width - spacing;
            let minimum = main.2.min(pixels / 2);
            let ratio = master_ratio.clamp(0.2, 0.8);
            let master = ((pixels as f64 * ratio).round() as i32).clamp(minimum, pixels - minimum);
            let stack = (pixels - master).max(1);
            // Anchor opposite edges so even a one-pixel split keeps both sides visible.
            let stack_x = x + (width - stack);
            let mut out = Vec::with_capacity(count);
            out.push(rect(x, y, master.max(1), height));
            for i in 0..count - 1 {
                let (y, h) = row(i);
                out.push(rect(stack_x, y, stack, h));
            }
            out
        }
    }
}

fn snap_rect(action: CompLayoutAction, step: u8, workarea: Rect) -> Option<Rect> {
    let (wx, wy, ww, wh) = workarea;
    let fraction = match step {
        1 => 1.0 / 3.0,
        2 => 2.0 / 3.0,
        _ => 0.5,
    };
    let edge_w = ((ww as f64 * fraction).round() as i32).max(1);
    let edge_h = ((wh as f64 * fraction).round() as i32).max(1);
    let hw = (ww / 2).max(1);
    let hh = (wh / 2).max(1);
    let tw = (ww / 3).max(1);
    let two_tw = ((ww * 2) / 3).max(1);
    match action {
        CompLayoutAction::SnapLeftHalf => Some((wx, wy, edge_w, wh)),
        CompLayoutAction::SnapRightHalf => Some((wx + ww - edge_w, wy, edge_w, wh)),
        CompLayoutAction::SnapTopHalf => Some((wx, wy, ww, edge_h)),
        CompLayoutAction::SnapBottomHalf => Some((wx, wy + wh - edge_h, ww, edge_h)),
        CompLayoutAction::SnapTopLeft => Some((wx, wy, hw, hh)),
        CompLayoutAction::SnapTopRight => Some((wx + ww - hw, wy, hw, hh)),
        CompLayoutAction::SnapBottomLeft => Some((wx, wy + wh - hh, hw, hh)),
        CompLayoutAction::SnapBottomRight => Some((wx + ww - hw, wy + wh - hh, hw, hh)),
        CompLayoutAction::SnapFirstThird => Some((wx, wy, tw, wh)),
        CompLayoutAction::SnapCenterThird => Some((wx + (ww - tw) / 2, wy, tw, wh)),
        CompLayoutAction::SnapLastThird => Some((wx + ww - tw, wy, tw, wh)),
        CompLayoutAction::SnapFirstTwoThirds => Some((wx, wy, two_tw, wh)),
        CompLayoutAction::SnapLastTwoThirds => Some((wx + ww - two_tw, wy, two_tw, wh)),
        CompLayoutAction::Maximize => Some((wx, wy, ww, wh)),
        CompLayoutAction::AlmostMaximize => {
            let aw = ((ww as f64) * 0.92).round() as i32;
            let ah = ((wh as f64) * 0.92).round() as i32;
            Some((wx + (ww - aw) / 2, wy + (wh - ah) / 2, aw, ah))
        }
        CompLayoutAction::ReasonableSize | CompLayoutAction::CenterFocused => {
            let rw = ((ww as f64) * 0.70).round() as i32;
            let rh = ((wh as f64) * 0.72).round() as i32;
            Some((wx + (ww - rw) / 2, wy + (wh - rh) / 2, rw, rh))
        }
        _ => None,
    }
}

mod layout;
use layout::{CompLayout, WindowEffect};

const ABOVE_WINDOWS: [Layer; 2] = [Layer::Overlay, Layer::Top];

fn hit_test_stack<T>(
    mut layer: impl FnMut(Layer) -> Option<T>,
    window: impl FnOnce() -> Option<T>,
) -> Option<T> {
    ABOVE_WINDOWS
        .into_iter()
        .find_map(&mut layer)
        .or_else(window)
        .or_else(|| layer(Layer::Bottom))
        .or_else(|| layer(Layer::Background))
}

pub(crate) fn surface_mapped(surface: &WlSurface) -> bool {
    surface.alive()
        && with_renderer_surface_state(surface, |state| state.buffer().is_some()) == Some(true)
}

#[derive(Default)]
pub(crate) struct SurfaceMapping {
    // None until the first buffer: initial configures need a slot, but a
    // previously mapped surface must give its slot up until it maps again.
    mapped: Cell<Option<bool>>,
}

impl SurfaceMapping {
    pub(crate) fn for_window(window: &Window) -> &Self {
        window.user_data().get_or_insert(Self::default)
    }

    pub(crate) fn commit(&self, mapped: bool) -> bool {
        if self.mapped.get().unwrap_or(false) == mapped {
            return false;
        }
        self.mapped.set(Some(mapped));
        true
    }

    pub(crate) fn participates(&self) -> bool {
        self.mapped.get() != Some(false)
    }
}

fn layout_focus(
    selected: usize,
    slots: impl Iterator<Item = usize>,
    top_mapped: impl FnOnce() -> Option<usize>,
) -> usize {
    let mut last_slot = 0;
    for id in slots {
        if id == selected {
            return selected;
        }
        last_slot = id;
    }
    top_mapped().unwrap_or(last_slot)
}

fn mapped_window(window: &Window) -> Option<&WlSurface> {
    let root = window.toplevel()?.wl_surface();
    (window.alive() && surface_mapped(root)).then_some(root)
}

// Validate both the focused child and its owner: destroying the role need not
// destroy its wl_surface, and a null-buffer commit unmaps a still-live role.
fn focus_root(space: &Space<Window>, surface: &WlSurface) -> Option<WlSurface> {
    if !std::iter::successors(Some(surface.clone()), get_parent).all(|s| surface_mapped(&s)) {
        return None;
    }
    if let Some(layer) = space.layer_for_surface(surface, WindowSurfaceType::ALL) {
        let root = layer.wl_surface();
        return (layer.alive() && layer.can_receive_keyboard_focus() && surface_mapped(root))
            .then(|| root.clone());
    }
    space.elements().rev().find_map(|window| {
        let root = mapped_window(window)?;
        if !root.id().same_client_as(&surface.id()) {
            return None;
        }
        let mut owns = root == surface;
        if !owns {
            window.with_surfaces(|child, _| owns |= child == surface);
        }
        owns.then(|| root.clone())
    })
}

struct ExclusiveFocus<S> {
    root: S,
    restore: Option<S>,
}

// A temporary exclusive layer must not replace the user's selection, even if
// another exclusive layer supersedes it before it goes away.
fn keyboard_target<S: Clone + Eq>(
    active: &mut Option<ExclusiveFocus<S>>,
    exclusive: Option<S>,
    current: Option<S>,
    window: Option<S>,
    request_window: bool,
    owner: impl Fn(&S) -> Option<S>,
) -> Option<S> {
    let restore = match active.take() {
        _ if request_window && window.is_some() => None,
        Some(previous) => previous.restore,
        None => current.clone(),
    };
    if let Some(root) = exclusive {
        let target = current
            .filter(|surface| owner(surface).as_ref() == Some(&root))
            .unwrap_or_else(|| root.clone());
        *active = Some(ExclusiveFocus { root, restore });
        return Some(target);
    }
    restore
        .filter(|surface| owner(surface).is_some())
        .or(window)
}

pub struct Alpenglowed {
    #[cfg_attr(not(feature = "winit"), allow(dead_code))]
    pub start_time: Instant,
    pub display_handle: DisplayHandle,
    pub loop_signal: LoopSignal,
    pub socket_name: String,

    pub space: Space<Window>,
    pub popups: PopupManager,
    // Layer roles outlive their membership in Smithay's per-output layer map.
    pub(crate) layers: Vec<(Output, LayerSurface)>,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub seat: Seat<Self>,
    pub last_press: Option<(Serial, WlSurface)>,

    layout: CompLayout,
    pub windows: Vec<(usize, Window)>,
    pub next_window_id: usize,
    // Stable window ID; zero means no window is focused.
    pub focused_index: usize,
    exclusive_focus: Option<ExclusiveFocus<WlSurface>>,
    pub fullscreen_restore: Vec<(Window, Rect)>,
    pub ipc_socket_path: Option<PathBuf>,

    /// Wakes the nested winit window to redraw without busy-spinning.
    pub redraw_ping: Option<Ping>,
}

impl Alpenglowed {
    pub fn new(event_loop: &mut EventLoop<'static, Self>, display: Display<Self>) -> Self {
        let display_handle = display.handle();
        let loop_signal = event_loop.get_signal();

        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);

        let mut seat: Seat<Self> = seat_state.new_wl_seat(&display_handle, "alpenglowed");
        seat.add_keyboard(Default::default(), 200, 25)
            .expect("a seat with no keyboard is not a desktop");
        seat.add_pointer();

        let socket_name = Self::init_socket(event_loop, display);
        let ipc_socket_path = Self::init_ipc_socket(event_loop)
            .inspect_err(|error| tracing::warn!(%error, "session control socket unavailable"))
            .ok();

        let initial_mode = std::env::var("ALPENGLOWED_MODE")
            .ok()
            .and_then(|m| CompWindowMode::from_label(&m))
            .unwrap_or(CompWindowMode::NiriStrip);

        Self {
            start_time: Instant::now(),
            display_handle,
            loop_signal,
            socket_name,
            space: Space::default(),
            popups: PopupManager::default(),
            layers: Vec::new(),
            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            seat,
            last_press: None,
            layout: CompLayout::new(initial_mode),
            windows: Vec::new(),
            next_window_id: 1,
            focused_index: 0,
            exclusive_focus: None,
            fullscreen_restore: Vec::new(),
            ipc_socket_path,
            redraw_ping: None,
        }
    }

    pub fn queue_redraw(&self) {
        if let Some(ping) = &self.redraw_ping {
            ping.ping();
        }
    }

    pub fn output_workarea(&self) -> (i32, i32, i32, i32) {
        if let Some(output) = self.space.outputs().next() {
            let map = layer_map_for_output(output);
            let zone = map.non_exclusive_zone();
            if zone.size.w > 0 && zone.size.h > 0 {
                return (zone.loc.x, zone.loc.y, zone.size.w, zone.size.h);
            }
            if let Some(geo) = self.space.output_geometry(output) {
                return (geo.loc.x, geo.loc.y, geo.size.w.max(1), geo.size.h.max(1));
            }
        }
        (0, 0, 1440, 900)
    }

    pub fn set_fullscreen(
        &mut self,
        surface: &ToplevelSurface,
        fullscreen: bool,
        output: Option<Output>,
    ) {
        let window = self
            .windows
            .iter()
            .find(|(_, win)| win.toplevel() == Some(surface))
            .map(|(_, win)| win.clone());
        if !fullscreen {
            surface.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.fullscreen_output = None;
            });
            if let Some(pos) = self
                .fullscreen_restore
                .iter()
                .position(|(win, _)| Some(win) == window.as_ref())
            {
                let (win, (x, y, w, h)) = self.fullscreen_restore.remove(pos);
                surface.with_pending_state(|state| state.size = Some((w, h).into()));
                self.space.map_element(win, (x, y), false);
            }
            surface.send_configure();
            return;
        }
        let output = output
            .or_else(|| {
                surface.with_pending_state(|state| {
                    state
                        .fullscreen_output
                        .as_ref()
                        .and_then(Output::from_resource)
                })
            })
            .or_else(|| self.space.outputs().next().cloned());
        let Some(output) = output else {
            return;
        };
        let Some(geo) = self.space.output_geometry(&output) else {
            return;
        };
        if let Some(win) = &window {
            if !self
                .fullscreen_restore
                .iter()
                .any(|(saved, _)| saved == win)
            {
                if let Some(rect) = self.window_rect(win) {
                    self.fullscreen_restore.push((win.clone(), rect));
                }
            }
        }
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Fullscreen);
            state.states.unset(xdg_toplevel::State::TiledLeft);
            state.states.unset(xdg_toplevel::State::TiledRight);
            state.states.unset(xdg_toplevel::State::TiledTop);
            state.states.unset(xdg_toplevel::State::TiledBottom);
            state.size = Some(geo.size);
            state.fullscreen_output = surface
                .wl_surface()
                .client()
                .and_then(|client| output.client_outputs(&client).next());
        });
        surface.send_pending_configure();
        if let Some(win) = window {
            self.space.map_element(win, geo.loc, false);
        }
        self.queue_redraw();
    }

    fn window_rect(&self, win: &Window) -> Option<Rect> {
        let loc = self.space.element_location(win)?;
        // A second shortcut may arrive before the client commits its new size.
        let size = win
            .toplevel()
            .and_then(|surface| surface.with_pending_state(|state| state.size))
            .unwrap_or_else(|| win.geometry().size);
        Some((loc.x, loc.y, size.w, size.h))
    }

    fn layout_windows(&self) -> impl Iterator<Item = &(usize, Window)> {
        self.windows
            .iter()
            .filter(|(_, win)| SurfaceMapping::for_window(win).participates())
    }

    fn active_window_ids(&self) -> Vec<usize> {
        self.layout_windows()
            .filter(|(_, win)| {
                !win.toplevel().is_some_and(|surface| {
                    surface
                        .with_pending_state(|s| s.states.contains(xdg_toplevel::State::Fullscreen))
                })
            })
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn relayout(&mut self) {
        self.relayout_with_focus(None);
    }

    pub(crate) fn relayout_with_focus(&mut self, request: Option<usize>) {
        // Unmapped roles keep their column membership and floating geometry.
        let live: Vec<_> = self.windows.iter().map(|(id, _)| *id).collect();
        self.layout.sync_windows(&live);
        // Placing tiles changes the stack, so recover the top mapped window first.
        let selected = request.unwrap_or(self.focused_index);
        let slots = self.layout_windows().map(|(id, _)| *id);
        self.focused_index = layout_focus(selected, slots, || {
            let top = self
                .space
                .elements()
                .rev()
                .find(|w| mapped_window(w).is_some())?;
            self.windows
                .iter()
                .find(|(_, w)| w == top)
                .map(|(id, _)| *id)
        });
        if self.focused_index != selected {
            self.layout.reveal_focus();
        }

        let active = self.active_window_ids();
        let fullscreen: Vec<_> = self
            .layout_windows()
            .filter(|(id, _)| !active.contains(id))
            .filter_map(|(_, win)| win.toplevel().cloned())
            .collect();
        for surface in fullscreen {
            self.set_fullscreen(&surface, true, None);
        }

        let workarea = self.output_workarea();
        for (id, (x, y, w, h)) in self
            .layout
            .rectangles(workarea, &active, self.focused_index)
        {
            let Some((_, win)) = self.windows.iter().find(|(other, _)| *other == id) else {
                continue;
            };
            if let Some(toplevel) = win.toplevel() {
                let floating = self.layout.is_floating(id);
                toplevel.with_pending_state(|state| {
                    state.size = Some((w, h).into());
                    for edge in [
                        xdg_toplevel::State::TiledLeft,
                        xdg_toplevel::State::TiledRight,
                        xdg_toplevel::State::TiledTop,
                        xdg_toplevel::State::TiledBottom,
                    ] {
                        if floating {
                            state.states.unset(edge);
                        } else {
                            state.states.set(edge);
                        }
                    }
                });
                toplevel.send_pending_configure();
            }
            self.space.map_element(win.clone(), (x, y), false);
        }

        // Mapping changes stacking order, independently of who owns the keyboard.
        if let Some((_, win)) = self.windows.iter().find(|(id, win)| {
            *id == self.focused_index && SurfaceMapping::for_window(win).participates()
        }) {
            self.space.raise_element(win, true);
        }
        self.sync_keyboard_focus(request.is_some());
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    pub(crate) fn can_focus_surface(&self, surface: &WlSurface) -> bool {
        focus_root(&self.space, surface).is_some_and(|root| {
            self.exclusive_focus
                .as_ref()
                .is_none_or(|active| root == active.root)
        })
    }

    pub(crate) fn sync_keyboard_focus(&mut self, request_window: bool) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        // Smithay caches keyboard interactivity but leaves seat policy to us.
        // Initial (bufferless) commits and lower layers never claim exclusivity.
        let exclusive = ABOVE_WINDOWS.into_iter().find_map(|level| {
            self.space.outputs().find_map(|output| {
                let map = layer_map_for_output(output);
                let mut layers = map.layers_on(level).rev();
                layers
                    .find(|layer| {
                        layer.alive()
                            && layer.cached_state().keyboard_interactivity
                                == KeyboardInteractivity::Exclusive
                            && surface_mapped(layer.wl_surface())
                    })
                    .map(|layer| layer.wl_surface().clone())
            })
        });
        // A selected toplevel waiting for its first buffer still owns its slot.
        // Falling back here would let an earlier commit steal selection via focus_changed.
        let window = match self
            .layout_windows()
            .find(|(id, _)| *id == self.focused_index)
        {
            Some((_, win)) => mapped_window(win),
            None if !request_window => self.space.elements().rev().find_map(mapped_window),
            None => None,
        }
        .cloned();
        let current = keyboard.current_focus();
        let target = keyboard_target(
            &mut self.exclusive_focus,
            exclusive,
            current.clone(),
            window,
            request_window,
            |surface| focus_root(&self.space, surface),
        );
        if current != target {
            // PopupKeyboardGrab ignores set_focus even if the popup unmapped
            // or its still-live parent just relinquished exclusivity.
            if keyboard.is_grabbed() {
                keyboard.unset_grab(self);
            }
            if target.is_none() {
                self.last_press = None;
            }
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
    }

    pub fn apply_layout_action(&mut self, action: CompLayoutAction) {
        let focused = self
            .layout_windows()
            .find(|(id, _)| *id == self.focused_index)
            .map(|(_, win)| win.clone());
        let current = focused.as_ref().and_then(|win| {
            self.fullscreen_restore
                .iter()
                .find(|(saved, _)| saved == win)
                .map(|(_, rect)| *rect)
                .or_else(|| self.window_rect(win))
        });
        let area = self.output_workarea();
        // Fullscreen windows can take focus, but initial bufferless toplevels cannot.
        let active = if action.cycles_windows() {
            self.windows
                .iter()
                .filter_map(|(id, win)| mapped_window(win).map(|_| *id))
                .collect()
        } else {
            self.active_window_ids()
        };
        let effect = self.layout.apply(
            action,
            area,
            &mut self.windows,
            &active,
            &mut self.focused_index,
            current,
        );
        if let Some(surface) = focused.as_ref().and_then(Window::toplevel) {
            match effect {
                WindowEffect::Close => {
                    surface.send_close();
                    return;
                }
                WindowEffect::Fullscreen(enabled) => self.set_fullscreen(surface, enabled, None),
                WindowEffect::Relayout => {}
            }
        }
        self.relayout_with_focus(action.requests_window_focus().then_some(self.focused_index));
    }

    pub fn handle_ipc_command(&mut self, cmd: CompIpcCommand) -> Result<(), String> {
        match cmd {
            CompIpcCommand::SetWindowMode(mode) => {
                tracing::info!(mode = mode.label(), "compositor window mode updated");
                self.layout.set_mode(mode);
                self.relayout();
            }
            CompIpcCommand::CycleWindowMode => {
                self.layout.set_mode(self.layout.mode.next());
                tracing::info!(
                    mode = self.layout.mode.label(),
                    "compositor window mode cycled"
                );
                self.relayout();
            }
            CompIpcCommand::FocusWindow(id) => {
                if !self.windows.iter().any(|(window_id, _)| *window_id == id) {
                    return Err(format!("unknown window {id}"));
                }
                self.layout.reveal_focus();
                self.relayout_with_focus(Some(id));
            }
            CompIpcCommand::Layout(action) => {
                self.apply_layout_action(action);
            }
            CompIpcCommand::DesktopAction(action) => match action.as_str() {
                "apps" => self
                    .spawn_tinycast_bar()
                    .map_err(|e| format!("could not start launcher: {e}"))?,
                "terminal" => {
                    let child = Command::new("foot")
                        .spawn()
                        .or_else(|_| Command::new("alacritty").spawn())
                        .or_else(|_| Command::new("kitty").spawn())
                        .map_err(|e| format!("could not start terminal: {e}"))?;
                    reap_child(child);
                }
                "logout" => {
                    self.loop_signal.stop();
                }
                _ => {
                    return Err(format!(
                        "alpenglowed-comp does not implement desktop action `{action}`"
                    ))
                }
            },
        }
        Ok(())
    }

    pub fn spawn_tinycast_bar(&self) -> std::io::Result<()> {
        let bin = std::env::var("ALPENGLOWED_BIN").unwrap_or_else(|_| "alpenglowed".to_string());
        let mut cmd = Command::new(bin);
        cmd.env("WAYLAND_DISPLAY", &self.socket_name);
        if let Some(ref ipc) = self.ipc_socket_path {
            cmd.env("ALPENGLOW_SESSION_CONTROL", ipc);
        }
        reap_child(cmd.spawn()?);
        Ok(())
    }

    fn init_ipc_socket(event_loop: &mut EventLoop<'static, Self>) -> std::io::Result<PathBuf> {
        let requested = std::env::var_os("ALPENGLOW_SESSION_CONTROL").map(PathBuf::from);
        // Even if setup fails, our children must not control the parent session.
        std::env::remove_var("ALPENGLOW_SESSION_CONTROL");
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let (listener, path) = crate::ipc::bind_session(requested, &runtime)?;
        crate::ipc::listen(event_loop, listener, |state, payload| {
            let command = parse_ipc_json(payload).ok_or_else(|| "invalid command".to_string())?;
            state.handle_ipc_command(command)
        })?;
        std::env::set_var("ALPENGLOW_SESSION_CONTROL", &path);
        Ok(path)
    }

    /// Listen, and hand every readable client fd back to wayland-server.
    fn init_socket(event_loop: &mut EventLoop<'static, Self>, display: Display<Self>) -> String {
        let source = ListeningSocketSource::new_auto().expect("no wayland socket available");
        let socket_name = source.socket_name().to_string_lossy().into_owned();
        let handle = event_loop.handle();

        handle
            .insert_source(source, move |stream, _, state| {
                state
                    .display_handle
                    .insert_client(stream, Arc::new(ClientState::default()))
                    .expect("client insert");
            })
            .expect("listening socket source");

        handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, state| {
                    // Safety: the display is only ever dispatched from here.
                    unsafe { display.get_mut().dispatch_clients(state).unwrap() };
                    Ok(PostAction::Continue)
                },
            )
            .expect("wayland display source");

        socket_name
    }

    /// What is under the pointer, in surface-local coordinates.
    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let layers = self.space.output_under(pos).next().and_then(|output| {
            let origin = self.space.output_geometry(output)?.loc;
            Some((origin, layer_map_for_output(output)))
        });
        hit_test_stack(
            |level| {
                let (origin, map) = layers.as_ref()?;
                // layer_under only checks bounding boxes. An input-region hole
                // must also fall through to earlier surfaces on the same layer.
                map.layers_on(level).rev().find_map(|layer| {
                    if !layer.alive() || !surface_mapped(layer.wl_surface()) {
                        return None;
                    }
                    let location = *origin + map.layer_geometry(layer)?.loc;
                    let (surface, offset) =
                        layer.surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)?;
                    Some((surface, (location + offset).to_f64()))
                })
            },
            || {
                let (window, location) = self.space.element_under(pos)?;
                let (surface, offset) =
                    window.surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)?;
                Some((surface, (location + offset).to_f64()))
            },
        )
    }
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

fn reap_child(
    mut child: Child,
) -> std::thread::JoinHandle<std::io::Result<std::process::ExitStatus>> {
    std::thread::spawn(move || child.wait())
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toplevel_keeps_its_initial_slot_but_releases_it_between_mappings() {
        let tile = SurfaceMapping::default();
        let mut layout = CompLayout::new(CompWindowMode::Tiling);
        let area = (0, 0, 1200, 900);
        layout.sync_windows(&[10, 42]);
        let single = layout.rectangles(area, &[10], 10);
        let mut tiles = || {
            let active: &[usize] = if tile.participates() {
                &[10, 42]
            } else {
                &[10]
            };
            layout.rectangles(area, active, 10)
        };

        let initial = tiles();
        assert_eq!(initial.len(), 2);
        assert!(!tile.commit(false));
        assert_eq!(tiles(), initial);
        assert!(tile.commit(true));
        assert!(!tile.commit(true));
        assert_eq!(tiles(), initial);

        // The unfocused window (42) detaches, then repeats its configure handshake.
        assert!(tile.commit(false));
        assert_eq!(tiles(), single);
        assert!(!tile.commit(false));
        assert_eq!(tiles(), single);
        assert!(tile.commit(true));
        assert_eq!(tiles(), initial);
    }

    #[test]
    fn strip_reveals_the_mapped_replacement_when_the_selected_window_detaches() {
        let mut layout = CompLayout::new(CompWindowMode::NiriStrip);
        let area = (0, 0, 1200, 800);
        let live = [1, 2, 3, 4, 5];
        layout.sync_windows(&live);
        let second = SurfaceMapping::default();
        let slots = || {
            live.into_iter()
                .filter(|id| *id != 2 || second.participates())
        };
        assert_eq!(layout_focus(2, slots(), || Some(5)), 2);

        second.commit(true);
        layout.rectangles(area, &live, 5);
        layout.rectangles(area, &live, 2);
        second.commit(false);
        let active: Vec<_> = slots().collect();
        let focus = layout_focus(2, active.iter().copied(), || Some(5));
        let rects = layout.rectangles(area, &active, focus);
        assert_eq!(focus, 5);
        assert_eq!(rects.last(), Some(&(5, (600, 8, 592, 784))));
    }

    #[test]
    fn replacement_prefers_the_stack_to_a_newer_bufferless_slot() {
        assert_eq!(layout_focus(2, [1, 3, 4].into_iter(), || Some(1)), 1);
        assert_eq!(layout_focus(2, [3, 4].into_iter(), || None), 4);
        assert_eq!(layout_focus(2, std::iter::empty(), || None), 0);
    }

    #[test]
    fn pointer_falls_through_windows_to_bottom_then_background() {
        let hit = |inputs: &[&'static str]| {
            let accepts = |name| inputs.contains(&name).then_some(name);
            hit_test_stack(
                |level| match level {
                    Layer::Overlay => accepts("overlay"),
                    Layer::Top => accepts("panel"),
                    Layer::Bottom => accepts("dock"),
                    Layer::Background => accepts("wallpaper"),
                },
                || accepts("app"),
            )
        };
        let stack = ["overlay", "panel", "app", "dock", "wallpaper"];
        for (i, surface) in stack.iter().enumerate() {
            assert_eq!(hit(&stack[i..]), Some(*surface));
        }
        assert_eq!(hit(&[]), None);
    }

    #[test]
    fn geometry_preserves_layer_children_but_explicit_focus_selects_the_window() {
        let target = |action: CompLayoutAction| {
            keyboard_target(
                &mut None,
                None,
                Some("panel child"),
                Some("app"),
                action.requests_window_focus(),
                |_| Some("panel"),
            )
        };
        assert_eq!(
            target(CompLayoutAction::ScrollViewportRight),
            Some("panel child")
        );
        assert_eq!(target(CompLayoutAction::FocusFirst), Some("app"));
        assert_eq!(target(CompLayoutAction::FocusColumnRight), Some("app"));
    }

    #[test]
    fn stacked_exclusive_layers_restore_the_original_interactive_layer() {
        let mut active = None;
        let mut focus = Some("panel");
        let mut commit = |exclusive: Option<&'static str>| {
            focus = keyboard_target(&mut active, exclusive, focus, Some("app"), false, |s| {
                Some(*s)
            });
            focus
        };
        assert_eq!(commit(Some("launcher")), Some("launcher"));
        assert_eq!(commit(Some("prompt")), Some("prompt"));
        assert_eq!(commit(Some("launcher")), Some("launcher"));
        assert_eq!(commit(None), Some("panel"));
    }

    #[test]
    fn explicit_window_selection_waits_for_exclusive_focus_to_end() {
        let mut active = None;
        let mut focus = Some("panel");
        let mut update = |exclusive: Option<&'static str>, request| {
            focus = keyboard_target(&mut active, exclusive, focus, Some("app"), request, |s| {
                Some(*s)
            });
            focus
        };
        assert_eq!(update(Some("prompt"), false), Some("prompt"));
        assert_eq!(update(Some("prompt"), true), Some("prompt"));
        assert_eq!(update(None, false), Some("app"));
    }

    #[test]
    fn unavailable_layers_fall_back_to_a_live_window_or_clear_focus() {
        for exclusive in [Some("prompt"), None] {
            for window in [Some("app"), None] {
                let mut active = None;
                let focus =
                    keyboard_target(&mut active, exclusive, Some("panel"), window, false, |s| {
                        Some(*s)
                    });
                assert_eq!(
                    keyboard_target(&mut active, None, focus, window, false, |_| None),
                    window
                );
            }
        }
    }

    #[test]
    fn exclusive_layer_keeps_its_focused_popup_until_the_popup_disappears() {
        let mut active = None;
        let focus = keyboard_target(
            &mut active,
            Some("launcher"),
            Some("popup"),
            None,
            false,
            |_| Some("launcher"),
        );
        assert_eq!(focus, Some("popup"));
        assert_eq!(
            keyboard_target(&mut active, Some("launcher"), focus, None, false, |_| None),
            Some("launcher")
        );
    }

    #[test]
    fn parse_ipc_json_should_decode_session_requests() {
        assert_eq!(
            parse_ipc_json(r#"{"kind":"set_window_mode","mode":"tiling"}"#),
            Some(CompIpcCommand::SetWindowMode(CompWindowMode::Tiling))
        );
        assert_eq!(
            parse_ipc_json(r#"{"type":"set_window_mode","mode":"niri"}"#),
            Some(CompIpcCommand::SetWindowMode(CompWindowMode::NiriStrip))
        );
        assert_eq!(
            parse_ipc_json(r#"{"kind":"cycle_window_mode"}"#),
            Some(CompIpcCommand::CycleWindowMode)
        );
        assert_eq!(
            parse_ipc_json(r#"{"kind":"focus_window","id":3}"#),
            Some(CompIpcCommand::FocusWindow(3))
        );
        assert_eq!(
            parse_ipc_json(r#"{"kind":"layout","action":"snap_left_half"}"#),
            Some(CompIpcCommand::Layout(CompLayoutAction::SnapLeftHalf))
        );
        assert_eq!(
            parse_ipc_json(r#"{"kind":"layout","action":"next_display"}"#),
            Some(CompIpcCommand::Layout(CompLayoutAction::FocusNext))
        );
        assert_eq!(
            parse_ipc_json(r#"{"kind":"layout","action":"previous_display"}"#),
            Some(CompIpcCommand::Layout(CompLayoutAction::FocusPrevious))
        );
        assert_eq!(
            parse_ipc_json(r#"{"type":"layout","action":"cycle_column_width"}"#),
            Some(CompIpcCommand::Layout(CompLayoutAction::CycleColumnWidth))
        );
        assert_eq!(
            parse_ipc_json(r#"{"kind":"desktop_action","action":"apps"}"#),
            Some(CompIpcCommand::DesktopAction("apps".to_string()))
        );
    }

    #[test]
    fn session_commands_only_read_top_level_fields() {
        assert_eq!(
            parse_ipc_json(r#"{"kind":"desktop_action","action":"type","x":"cycle_window_mode"}"#),
            Some(CompIpcCommand::DesktopAction("type".to_string()))
        );
        assert_eq!(
            parse_ipc_json(
                r#"{"nested":{"type":"cycle_window_mode"},"kind":"focus_window","id":7}"#
            ),
            Some(CompIpcCommand::FocusWindow(7))
        );
        assert_eq!(
            parse_ipc_json(r#"{"x":"kind","y":"cycle_window_mode"}"#),
            None
        );
        assert_eq!(parse_ipc_json(r#"{"type":"focus_window","id":2.5}"#), None);
        assert_eq!(parse_ipc_json(r#"{"type":"cycle_window_mode""#), None);
    }

    #[test]
    fn child_reaper_waits_and_collects_exit_status() {
        let child = Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .spawn()
            .unwrap();
        assert_eq!(reap_child(child).join().unwrap().unwrap().code(), Some(7));
    }

    #[test]
    fn niri_rectangles_resolve_sparse_window_ids_not_positions() {
        let cols = vec![
            CompNiriColumn {
                width: CompColumnWidth::OneHalf,
                window_indices: vec![10, 42],
            },
            CompNiriColumn {
                width: CompColumnWidth::Full,
                window_indices: vec![99],
            },
        ];
        let (rects, viewport) = compute_niri_strip_rects((0, 0, 1200, 800), &cols, Some(99), 0, 0);
        assert_eq!(
            rects.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![10, 42, 99]
        );
        assert_eq!(viewport, 600);
        assert_eq!(rects[2].1, (0, 0, 1200, 800));
    }

    #[test]
    fn compute_window_rects_should_tile_monocle_and_float() {
        let workarea = (0, 0, 1200, 800);
        let tiled = compute_window_rects(CompWindowMode::Tiling, workarea, 2, true, 0.5, 0);
        assert_eq!(tiled.len(), 2);
        assert_eq!(tiled[0], (0, 0, 600, 800));
        assert_eq!(tiled[1], (600, 0, 600, 800));

        let monocle = compute_window_rects(CompWindowMode::Monocle, workarea, 2, true, 0.5, 0);
        assert_eq!(monocle[0], (0, 0, 1200, 800));
        assert_eq!(monocle[1], (0, 0, 1200, 800));
    }

    #[test]
    fn cascades_stop_at_the_inset_edges_on_each_axis() {
        for (mode, step) in [(CompWindowMode::Floating, 32), (CompWindowMode::Stack, 24)] {
            let rects = compute_window_rects(mode, (0, 0, 1000, 600), 20, true, 0.5, 8);
            assert_eq!(rects[1], (8 + step, 8 + step, 738, 438));
            assert_eq!(rects[19], (254, 154, 738, 438));
            for (area, last) in [
                ((-100, 30, 200, 600), (-92, 184, 184, 438)),
                ((-100, 30, 1000, 120), (154, 38, 738, 104)),
                ((-100, 30, 7, 12), (-97, 35, 1, 2)),
            ] {
                assert_eq!(compute_window_rects(mode, area, 20, true, 0.5, 8)[19], last);
            }
        }
    }

    #[test]
    fn deep_tiling_stacks_share_all_pixels_in_either_orientation() {
        for (row, area, master) in [
            (true, (0, 0, 1000, 360), (8, 8, 586, 344)),
            (false, (-45, 32, 360, 1000), (-37, 40, 344, 586)),
        ] {
            let rects = compute_window_rects(CompWindowMode::Tiling, area, 8, row, 0.6, 8);
            assert_eq!(rects.len(), 8);
            assert_eq!(rects[0], master);
            let origin = if row { area.1 } else { area.0 };
            let mut edge = origin + 8;
            for &(x, y, w, h) in &rects[1..] {
                let (start, size) = if row { (y, h) } else { (x, w) };
                assert_eq!(start, edge);
                assert!((49..=50).contains(&size));
                edge += size;
            }
            assert_eq!(edge, origin + 360 - 8);
        }
    }

    #[test]
    fn narrow_master_splits_shrink_the_gap_before_the_windows() {
        for ratio in [0.2, 0.8] {
            let mode = CompWindowMode::Tiling;
            assert_eq!(
                compute_window_rects(mode, (-50, 30, 180, 200), 3, true, ratio, 8),
                [(-42, 38, 80, 184), (42, 38, 80, 88), (42, 134, 80, 88)]
            );
            assert_eq!(
                compute_window_rects(mode, (30, -50, 200, 132), 3, false, ratio, 8),
                [(38, -42, 184, 58), (38, 16, 88, 58), (134, 16, 88, 58)]
            );
        }
    }

    #[test]
    fn grid_fits_each_axis_independently_with_a_partial_last_row() {
        let rects =
            compute_window_rects(CompWindowMode::Grid, (-100, 20, 258, 125), 5, true, 0.5, 8);
        assert_eq!(rects.len(), 5);
        let first_h = rects[0].3;
        assert!((54..=55).contains(&first_h));
        for (i, &(x, y, w, h)) in rects.iter().enumerate() {
            assert_eq!((x, w), ([-92, -11, 70][i % 3], 80));
            if i < 3 {
                assert_eq!((y, h), (28, first_h));
            } else {
                assert_eq!((y, y + h), (28 + first_h, 137));
            }
        }
    }

    #[test]
    fn tiny_workareas_keep_each_tile_on_a_visible_pixel() {
        let area = (-10, 3, 1, 1);
        for mode in [
            CompWindowMode::Tiling,
            CompWindowMode::Grid,
            CompWindowMode::Monocle,
            CompWindowMode::Center,
            CompWindowMode::Floating,
            CompWindowMode::Stack,
        ] {
            for count in [1, 8] {
                assert_eq!(
                    compute_window_rects(mode, area, count, true, 0.5, 8),
                    vec![area; count]
                );
            }
        }
    }

    #[test]
    fn compute_niri_strip_rects_should_pan_and_stack_columns() {
        let workarea = (0, 0, 1200, 800);
        let cols = vec![
            CompNiriColumn {
                width: CompColumnWidth::OneHalf,
                window_indices: vec![0, 1],
            },
            CompNiriColumn {
                width: CompColumnWidth::TwoThirds,
                window_indices: vec![2],
            },
        ];
        let (rects, viewport_x) = compute_niri_strip_rects(workarea, &cols, Some(2), 0, 0);
        assert_eq!(rects.len(), 3);
        assert!(viewport_x > 0);
        // First two windows are stacked vertically in column 0
        assert_eq!(rects[0].1 .3, 400);
        assert_eq!(rects[1].1 .1, 400);
    }

    #[test]
    fn revealed_strip_columns_fit_even_on_a_narrow_output() {
        let columns = [
            CompNiriColumn {
                width: CompColumnWidth::Full,
                window_indices: vec![0],
            },
            CompNiriColumn {
                width: CompColumnWidth::OneThird,
                window_indices: vec![1],
            },
        ];
        for (width, x, expected_width) in [(80, -12, 64), (1, -20, 1)] {
            let area = (-20, 0, width, 100);
            let (right, offset) = compute_niri_strip_rects(area, &columns, Some(1), 0, 8);
            assert_eq!(right[1], (1, (x, 8, expected_width, 84)));
            assert!(offset > 0);
            let (left, offset) = compute_niri_strip_rects(area, &columns, Some(0), offset, 8);
            assert_eq!(left[0], (0, (x, 8, expected_width, 84)));
            assert_eq!(offset, 0);
        }
    }

    #[test]
    fn niri_bottom_row_stays_visible_in_a_deep_column() {
        let columns = [CompNiriColumn {
            width: CompColumnWidth::OneHalf,
            window_indices: (0..10).collect(),
        }];
        for (h, gap) in [(600, 0), (652, 4), (800, 8)] {
            let (rects, _) = compute_niri_strip_rects((0, 20, 1000, h), &columns, Some(9), 0, 8);
            let mut top = 28;
            for (_, (_, y, _, height)) in rects {
                assert_eq!(y, top);
                assert!(height > 0);
                top += height + gap;
            }
            assert_eq!(top - gap, 20 + h - 8);
        }
    }

    #[test]
    fn snap_rect_should_position_halves_quarters_and_thirds() {
        let workarea = (0, 0, 1200, 800);
        assert_eq!(
            snap_rect(CompLayoutAction::SnapLeftHalf, 0, workarea),
            Some((0, 0, 600, 800))
        );
        assert_eq!(
            snap_rect(CompLayoutAction::SnapRightHalf, 0, workarea),
            Some((600, 0, 600, 800))
        );
        assert_eq!(
            snap_rect(CompLayoutAction::SnapBottomRight, 0, workarea),
            Some((600, 400, 600, 400))
        );
        assert_eq!(
            snap_rect(CompLayoutAction::SnapFirstThird, 0, workarea),
            Some((0, 0, 400, 800))
        );
    }
}
