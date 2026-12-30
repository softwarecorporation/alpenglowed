//! Layout policy shared by compositor shortcuts and shell IPC. Window IDs are
//! stable across raises, changes of focus and rearrangement of the strip.

use std::collections::HashMap;

use super::{
    compute_niri_strip_rects, compute_window_rects, snap_rect, Alpenglowed, CompColumnWidth,
    CompLayoutAction, CompNiriColumn, CompWindowMode, CompWindowRect, Rect, ToplevelSurface,
};

const GAP: i32 = 8;

#[derive(Clone, Copy)]
enum Room {
    Auto,
    Focus,
    Stack,
    Columns,
    Grid,
}

impl Room {
    fn next(self) -> Self {
        match self {
            Self::Auto => Self::Focus,
            Self::Focus => Self::Stack,
            Self::Stack => Self::Columns,
            Self::Columns => Self::Grid,
            Self::Grid => Self::Auto,
        }
    }

    fn rectangles(self, (x, y, w, h): Rect, count: usize) -> Vec<Rect> {
        let room = match self {
            Self::Auto if count > 4 => Self::Grid,
            Self::Auto => Self::Focus,
            other => other,
        };
        // Round shared edges, not widths, so the last pane ends at the workarea boundary.
        let partition = |extent: i32, index: usize, parts: usize| {
            let edge = |i| (extent as f64 * i as f64 / parts as f64).round() as i32;
            let start = edge(index).min(extent - 1);
            (start, (edge(index + 1) - start).max(1))
        };
        (0..count)
            .map(|i| match room {
                Self::Focus | Self::Stack | Self::Auto => {
                    if count == 1 {
                        return (x, y, w, h);
                    }
                    let main = (w as f64 * 0.6).round() as i32;
                    if i == 0 {
                        return (x, y, main, h);
                    }
                    let (top, height) = if matches!(room, Self::Stack) {
                        let step = ((h - 180) / (count as i32 - 2).max(1)).clamp(1, 32);
                        let peek = (step * (i - 1) as i32).min(h - 1);
                        (peek, h - peek)
                    } else {
                        partition(h, i - 1, count - 1)
                    };
                    let side = main.min(w - 1);
                    (x + side, y + top, w - side, height)
                }
                Self::Columns => {
                    let (left, width) = partition(w, i, count);
                    (x + left, y, width, h)
                }
                Self::Grid => {
                    let cols = (count as f64).sqrt().ceil() as usize;
                    let (left, width) = partition(w, i % cols, cols);
                    let (top, height) = partition(h, i / cols, count.div_ceil(cols));
                    (x + left, y + top, width, height)
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
enum RestorePoint {
    Tiled,
    Floating(Rect),
}

struct Floating {
    rect: Rect,
    snap: Option<(CompLayoutAction, u8)>,
}

impl Floating {
    fn manual(rect: Rect) -> Self {
        Self { rect, snap: None }
    }

    fn geometry(&self, area: Rect) -> Rect {
        if let Some((action, step)) = self.snap {
            if let Some(rect) = snap_rect(action, step, area) {
                return rect;
            }
        }
        let (ax, ay, aw, ah) = area;
        let (x, y, w, h) = self.rect;
        let w = w.clamp(1, aw);
        let h = h.clamp(1, ah);
        (x.clamp(ax, ax + aw - w), y.clamp(ay, ay + ah - h), w, h)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum WindowEffect {
    Relayout,
    Fullscreen(bool),
    Close,
}

impl Alpenglowed {
    pub(crate) fn interrupt_snap_for_toplevel(&mut self, surface: &ToplevelSurface) {
        let area = self.output_workarea();
        self.layout
            .interrupt_client_snap(&self.windows, area, |win| win.toplevel() == Some(surface));
    }
}

pub(super) struct CompLayout {
    pub(super) mode: CompWindowMode,
    room: Room,
    room_active: bool,
    master_axis_row: bool,
    master_ratio: f64,
    floating: HashMap<usize, Floating>,
    // Moving, resizing or leaving floating mode breaks the snap anchor, not the restore point.
    restore: HashMap<usize, RestorePoint>,
    niri_columns: Vec<CompNiriColumn>,
    viewport_x: i32,
    // Repeated layouts at the same focus and size must not undo an explicit pan.
    manual_pan: Option<(usize, Rect)>,
}

impl CompLayout {
    pub(super) fn new(mode: CompWindowMode) -> Self {
        Self {
            mode,
            room: Room::Auto,
            room_active: false,
            master_axis_row: true,
            master_ratio: 0.5,
            floating: HashMap::new(),
            restore: HashMap::new(),
            niri_columns: Vec::new(),
            viewport_x: 0,
            manual_pan: None,
        }
    }

    pub(super) fn set_mode(&mut self, mode: CompWindowMode) {
        self.mode = mode;
        self.room_active = false;
        self.reveal_focus();
    }

    pub(super) fn reveal_focus(&mut self) {
        self.manual_pan = None;
    }

    pub(super) fn sync_windows(&mut self, live: &[usize]) {
        self.floating.retain(|id, _| live.contains(id));
        self.restore.retain(|id, _| live.contains(id));
        for col in &mut self.niri_columns {
            col.window_indices.retain(|id| live.contains(id));
        }
        self.niri_columns
            .retain(|col| !col.window_indices.is_empty());
        for &id in live {
            if !self
                .niri_columns
                .iter()
                .any(|col| col.window_indices.contains(&id))
            {
                self.niri_columns.push(CompNiriColumn {
                    width: CompColumnWidth::OneHalf,
                    window_indices: vec![id],
                });
            }
        }
        if live.is_empty() {
            self.viewport_x = 0;
            self.manual_pan = None;
        }
    }

    fn freeform(&self) -> bool {
        self.room_active
            || matches!(
                self.mode,
                CompWindowMode::Floating | CompWindowMode::Stack | CompWindowMode::Center
            )
    }

    pub(super) fn is_floating(&self, id: usize) -> bool {
        self.freeform() || self.floating.contains_key(&id)
    }

    fn tiled_ids(&self, active: &[usize]) -> Vec<usize> {
        active
            .iter()
            .copied()
            .filter(|id| !self.floating.contains_key(id))
            .collect()
    }

    pub(super) fn rectangles(
        &mut self,
        area: Rect,
        active: &[usize],
        focus: usize,
    ) -> Vec<CompWindowRect> {
        // In a cascade or room keep other windows in their existing slots.
        // In a tiled layout give the space of a new float to the remaining tiles.
        let ids = if self.freeform() {
            active.to_vec()
        } else {
            self.tiled_ids(active)
        };
        let mut out = if self.mode == CompWindowMode::NiriStrip && !self.room_active {
            // Fullscreen keeps its column membership for when it is restored,
            // but does not consume strip space while covering the output.
            let mut columns = self.niri_columns.clone();
            for col in &mut columns {
                col.window_indices.retain(|id| ids.contains(id));
            }
            columns.retain(|col| !col.window_indices.is_empty());
            let reveal = self.manual_pan != Some((focus, area));
            if reveal {
                self.reveal_focus();
            }
            let (rects, offset) = compute_niri_strip_rects(
                area,
                &columns,
                reveal.then_some(focus),
                self.viewport_x,
                GAP,
            );
            self.viewport_x = offset;
            rects
        } else {
            let rects = if self.room_active {
                self.room.rectangles(area, ids.len())
            } else {
                compute_window_rects(
                    self.mode,
                    area,
                    ids.len(),
                    self.master_axis_row,
                    self.master_ratio,
                    GAP,
                )
            };
            ids.into_iter()
                .zip(rects)
                .filter(|(id, _)| !self.floating.contains_key(id))
                .collect()
        };
        out.extend(
            active
                .iter()
                .filter_map(|id| self.floating.get(id).map(|win| (*id, win.geometry(area)))),
        );
        out
    }

    fn snap(&mut self, id: usize, action: CompLayoutAction, area: Rect, current: Rect) -> bool {
        let previous = self.floating.get(&id);
        let step = match previous.and_then(|win| win.snap) {
            Some((last, step)) if last == action => (step + 1) % 3,
            _ => 0,
        };
        let Some(rect) = snap_rect(action, step, area) else {
            return false;
        };
        let restore = if self.is_floating(id) {
            RestorePoint::Floating(current)
        } else {
            RestorePoint::Tiled
        };
        self.restore.entry(id).or_insert(restore);
        self.floating.insert(
            id,
            Floating {
                rect,
                snap: Some((action, step)),
            },
        );
        true
    }

    fn interrupt_client_snap<W>(
        &mut self,
        windows: &[(usize, W)],
        area: Rect,
        is_requester: impl Fn(&W) -> bool,
    ) {
        // A background toplevel can request fullscreen without taking focus.
        if let Some((id, _)) = windows.iter().find(|(_, win)| is_requester(win)) {
            self.interrupt_snap(*id, area);
        }
    }

    fn interrupt_snap(&mut self, id: usize, area: Rect) {
        if let Some(win) = self.floating.get_mut(&id).filter(|win| win.snap.is_some()) {
            // The workarea may have changed since the snap stored its initial rectangle.
            *win = Floating::manual(win.geometry(area));
        }
    }

    fn position(&mut self, id: usize, rect: Rect) {
        let win = self
            .floating
            .entry(id)
            .or_insert_with(|| Floating::manual(rect));
        win.rect = rect;
        win.snap = None;
    }

    fn column_action(&mut self, action: CompLayoutAction, focus: &mut usize, tiled: &[usize]) {
        use CompLayoutAction::*;
        if !tiled.contains(focus) {
            return;
        }
        let Some(pos) = self
            .niri_columns
            .iter()
            .position(|c| c.window_indices.contains(focus))
        else {
            return;
        };
        let first_visible = |idx: usize| {
            self.niri_columns[idx]
                .window_indices
                .iter()
                .find(|id| tiled.contains(id))
                .map(|&id| (idx, id))
        };
        let left = (0..pos).rev().find_map(first_visible);
        let right = (pos + 1..self.niri_columns.len()).find_map(first_visible);
        let adjacent = if matches!(action, FocusColumnLeft | MoveColumnLeft) {
            left
        } else {
            right
        };
        match action {
            FocusColumnLeft | FocusColumnRight => {
                if let Some((_, id)) = adjacent {
                    *focus = id;
                }
            }
            MoveColumnLeft | MoveColumnRight => {
                if let Some((target, _)) = adjacent {
                    self.niri_columns.swap(pos, target);
                }
            }
            CycleColumnWidth => self.niri_columns[pos].width = self.niri_columns[pos].width.next(),
            MaximizeColumn => {
                let width = &mut self.niri_columns[pos].width;
                *width = if *width == CompColumnWidth::Full {
                    CompColumnWidth::OneHalf
                } else {
                    CompColumnWidth::Full
                };
            }
            ConsumeWindowIntoColumn => {
                if let Some((donor, id)) = right.or(left) {
                    self.niri_columns[donor]
                        .window_indices
                        .retain(|&other| other != id);
                    self.niri_columns[pos].window_indices.push(id);
                    if self.niri_columns[donor].window_indices.is_empty() {
                        self.niri_columns.remove(donor);
                    }
                }
            }
            ExpelWindowFromColumn => {
                let col = &mut self.niri_columns[pos];
                if col
                    .window_indices
                    .iter()
                    .any(|id| id != focus && tiled.contains(id))
                {
                    let width = col.width;
                    col.window_indices.retain(|id| id != focus);
                    self.niri_columns.insert(
                        pos + 1,
                        CompNiriColumn {
                            width,
                            window_indices: vec![*focus],
                        },
                    );
                }
            }
            _ => {}
        }
    }

    // Swap the actual window entries for a conventional layout, but only the
    // two window IDs for a strip: column widths and other rows stay in place.
    fn move_tiled<W>(
        &mut self,
        action: CompLayoutAction,
        windows: &mut [(usize, W)],
        active: &[usize],
        focus: usize,
        area: Rect,
    ) {
        use CompLayoutAction::*;
        let rects = self.rectangles(area, active, focus);
        let Some(&(_, (x, y, w, h))) = rects.iter().find(|(id, _)| *id == focus) else {
            return;
        };
        let target = rects
            .iter()
            .filter(|(id, _)| !self.is_floating(*id))
            .filter_map(|&(id, (tx, ty, tw, th))| {
                let overlaps_y = ty < y + h && ty + th > y;
                let overlaps_x = tx < x + w && tx + tw > x;
                let distance = match action {
                    MoveLeft if overlaps_y && tx + tw <= x => x - tx - tw,
                    MoveRight if overlaps_y && tx >= x + w => tx - x - w,
                    MoveUp if overlaps_x && ty + th <= y => y - ty - th,
                    MoveDown if overlaps_x && ty >= y + h => ty - y - h,
                    _ => return None,
                };
                Some((distance, id))
            })
            .min_by_key(|&(distance, _)| distance);
        let Some((_, target)) = target else { return };
        if self.mode == CompWindowMode::NiriStrip {
            for id in self
                .niri_columns
                .iter_mut()
                .flat_map(|c| &mut c.window_indices)
            {
                if *id == focus {
                    *id = target;
                } else if *id == target {
                    *id = focus;
                }
            }
        } else if let (Some(a), Some(b)) = (
            windows.iter().position(|(id, _)| *id == focus),
            windows.iter().position(|(id, _)| *id == target),
        ) {
            windows.swap(a, b);
        }
    }

    pub(super) fn apply<W>(
        &mut self,
        action: CompLayoutAction,
        area: Rect,
        windows: &mut [(usize, W)],
        active: &[usize],
        focus: &mut usize,
        current: Option<Rect>,
    ) -> WindowEffect {
        use CompLayoutAction::*;
        if action == BalancePanes {
            self.master_ratio = 0.5;
            return WindowEffect::Relayout;
        }
        self.reveal_focus();
        let id = *focus;
        let fullscreen = id != 0 && !active.contains(&id);
        if let Some(rect) = current {
            if self.snap(id, action, area, rect) {
                return if fullscreen {
                    WindowEffect::Fullscreen(false)
                } else {
                    WindowEffect::Relayout
                };
            }
        }
        match action {
            CloseFocused => return WindowEffect::Close,
            ToggleFullscreen => {
                self.interrupt_snap(id, area);
                return WindowEffect::Fullscreen(!fullscreen);
            }
            Restore if fullscreen => return WindowEffect::Fullscreen(false),
            Restore => {
                self.floating.remove(&id);
                if let Some(RestorePoint::Floating(rect)) = self.restore.remove(&id) {
                    self.floating.insert(id, Floating::manual(rect));
                }
            }
            ToggleFloat => {
                if self.floating.remove(&id).is_none() {
                    if let Some(rect) = current {
                        self.position(id, rect);
                    }
                }
            }
            SplitRow => self.master_axis_row = true,
            SplitColumn => self.master_axis_row = false,
            FlipAxis => self.master_axis_row = !self.master_axis_row,
            Reset => {
                self.master_ratio = 0.5;
                self.room = Room::Auto;
                self.room_active = false;
                self.niri_columns.clear();
                self.viewport_x = 0;
                self.floating.clear();
                self.restore.clear();
            }
            GrowFocused | ExpandWindow | ShrinkFocused | ContractWindow if !fullscreen => {
                let grow = matches!(action, GrowFocused | ExpandWindow);
                if self.is_floating(id) {
                    if let Some((x, y, w, h)) = current {
                        let sign = if grow { 1 } else { -1 };
                        let w = (w + sign * 40).max(w.min(240));
                        let h = (h + sign * 28).max(h.min(180));
                        self.position(id, (x, y, w, h));
                    }
                } else if self.mode == CompWindowMode::Tiling {
                    let tiled = self.tiled_ids(active);
                    if tiled.len() > 1 {
                        let master = tiled[0] == id;
                        let delta = if grow == master { 0.05 } else { -0.05 };
                        self.master_ratio = (self.master_ratio + delta).clamp(0.2, 0.8);
                    }
                }
            }
            ScrollViewportLeft | ScrollViewportRight
                if self.mode == CompWindowMode::NiriStrip && !self.room_active =>
            {
                let step = (area.2 as f64 * 0.35).round() as i32;
                self.viewport_x += if action == ScrollViewportLeft {
                    -step
                } else {
                    step
                };
                self.manual_pan = Some((id, area));
            }
            FocusColumnLeft
            | FocusColumnRight
            | MoveColumnLeft
            | MoveColumnRight
            | CycleColumnWidth
            | MaximizeColumn
            | ConsumeWindowIntoColumn
            | ExpelWindowFromColumn => {
                self.column_action(action, focus, &self.tiled_ids(active));
            }
            _ if action.cycles_windows() && !active.is_empty() => {
                let pos = active.iter().position(|&other| other == id);
                let count = active.len();
                let target = match action {
                    FocusFirst => 0,
                    FocusLast => count - 1,
                    FocusPrevious => (pos.unwrap_or(0) + count - 1) % count,
                    _ => pos.map_or(0, |i| (i + 1) % count),
                };
                *focus = active[target];
            }
            MoveLeft | MoveRight | MoveUp | MoveDown | NudgeLeft | NudgeRight | NudgeUp
            | NudgeDown
                if !fullscreen =>
            {
                let nudge = matches!(action, NudgeLeft | NudgeRight | NudgeUp | NudgeDown);
                if nudge || self.is_floating(id) {
                    if let Some((x, y, w, h)) = current {
                        let step = if nudge { 24 } else { 48 };
                        let (dx, dy) = match action {
                            NudgeLeft | MoveLeft => (-step, 0),
                            NudgeRight | MoveRight => (step, 0),
                            NudgeUp | MoveUp => (0, -step),
                            _ => (0, step),
                        };
                        self.position(id, (x + dx, y + dy, w, h));
                    }
                } else {
                    self.move_tiled(action, windows, active, id, area);
                }
            }
            CycleRoomLayout | EnterRoomFocus | EnterRoomStack | EnterRoomColumns
            | EnterRoomGrid => {
                self.room = match action {
                    EnterRoomFocus => Room::Focus,
                    EnterRoomStack => Room::Stack,
                    EnterRoomColumns => Room::Columns,
                    EnterRoomGrid => Room::Grid,
                    _ => self.room.next(),
                };
                self.room_active = true;
                self.floating.clear();
            }
            _ => {}
        }
        WindowEffect::Relayout
    }
}

#[cfg(test)]
mod tests {
    use super::super::{parse_ipc_json, CompIpcCommand};
    use super::*;
    use CompLayoutAction::*;

    struct Desktop {
        layout: CompLayout,
        windows: Vec<(usize, ())>,
        focus: usize,
        area: Rect,
    }

    impl Desktop {
        fn new(mode: CompWindowMode, ids: &[usize]) -> Self {
            Self {
                layout: CompLayout::new(mode),
                windows: ids.iter().map(|&id| (id, ())).collect(),
                focus: ids[0],
                area: (20, 30, 1200, 900),
            }
        }

        fn ids(&self) -> Vec<usize> {
            self.windows.iter().map(|(id, _)| *id).collect()
        }

        fn rect(&mut self, id: usize) -> Rect {
            let active = self.ids();
            self.layout.sync_windows(&active);
            let rects = self.layout.rectangles(self.area, &active, self.focus);
            assert_eq!(rects.len(), active.len());
            rects.into_iter().find(|(other, _)| *other == id).unwrap().1
        }

        fn apply(&mut self, action: CompLayoutAction) {
            let current = self.rect(self.focus);
            let active = self.ids();
            assert_eq!(
                self.layout.apply(
                    action,
                    self.area,
                    &mut self.windows,
                    &active,
                    &mut self.focus,
                    Some(current)
                ),
                WindowEffect::Relayout
            );
        }
    }

    #[test]
    fn half_snaps_cycle_on_each_edge_and_restart_on_edge_change() {
        let mut desk = Desktop::new(CompWindowMode::Tiling, &[42]);
        let Some(CompIpcCommand::Layout(left)) =
            parse_ipc_json(r#"{"type":"layout","action":"snap_left_half"}"#)
        else {
            panic!("the shell snap command must decode");
        };
        for action in [left, SnapRightHalf, SnapTopHalf, SnapBottomHalf] {
            for (w, h) in [(600, 450), (400, 300), (800, 600), (600, 450)] {
                desk.apply(action);
                let expected = match action {
                    SnapLeftHalf => (20, 30, w, 900),
                    SnapRightHalf => (1220 - w, 30, w, 900),
                    SnapTopHalf => (20, 30, 1200, h),
                    _ => (20, 930 - h, 1200, h),
                };
                assert_eq!(desk.rect(42), expected);
            }
        }
        desk.area = (0, 40, 1000, 600);
        assert_eq!(desk.rect(42), (0, 340, 1000, 300));
    }

    #[test]
    fn interleaved_snaps_restore_manual_geometry_and_tiled_membership_independently() {
        let mut desk = Desktop::new(CompWindowMode::Tiling, &[10, 42, 99]);
        desk.apply(ToggleFloat);
        desk.apply(ContractWindow);
        desk.apply(NudgeRight);
        let manual = desk.rect(10);
        let tiled = desk.rect(42);
        desk.apply(SnapLeftHalf);
        desk.apply(FocusNext);
        desk.apply(Maximize);
        desk.apply(FocusPrevious);
        desk.apply(SnapLeftHalf);
        assert_eq!(desk.rect(10), (20, 30, 400, 900));
        desk.apply(SnapBottomRight);
        desk.apply(ContractWindow);
        desk.apply(SnapLeftHalf);
        desk.apply(Restore);
        assert!(desk.layout.is_floating(10));
        assert_eq!(desk.rect(10), manual);
        assert_eq!(desk.rect(42), desk.area);
        desk.apply(FocusNext);
        desk.apply(ContractWindow);
        desk.apply(NudgeRight);
        desk.apply(SnapTopHalf);
        desk.apply(Restore);
        assert!(!desk.layout.is_floating(42));
        assert_eq!(desk.rect(42), tiled);
    }

    #[test]
    fn changing_modes_clears_snap_geometry_but_preserves_the_first_restore_point() {
        for edit in [ToggleFloat, EnterRoomStack] {
            for resnap in [false, true] {
                let mut desk = Desktop::new(CompWindowMode::Tiling, &[10, 42]);
                desk.apply(ToggleFloat);
                desk.apply(ContractWindow);
                desk.apply(NudgeRight);
                let before = desk.rect(10);
                desk.apply(SnapLeftHalf);
                desk.apply(edit);
                assert_ne!(desk.rect(10), before);
                if resnap {
                    desk.apply(SnapLeftHalf);
                    assert_eq!(desk.rect(10), (20, 30, 600, 900));
                }
                desk.apply(Restore);
                assert_eq!(desk.rect(10), before);
            }
        }
    }

    #[test]
    fn floating_edits_resize_and_move_only_the_focused_window_and_survive_relayout() {
        for mode in [CompWindowMode::Floating, CompWindowMode::Stack] {
            let mut desk = Desktop::new(mode, &[10, 42]);
            let (x, y, w, h) = desk.rect(10);
            let other = desk.rect(42);
            desk.apply(ExpandWindow);
            assert_eq!(desk.rect(10), (x, y, w + 40, h + 28));
            desk.apply(ContractWindow);
            desk.apply(MoveDown);
            desk.apply(MoveRight);
            assert_eq!(desk.focus, 10);
            let moved = (x + 48, y + 48, w, h);
            assert_eq!(desk.rect(10), moved);
            desk.apply(SnapRightHalf);
            desk.apply(FocusNext);
            assert_eq!(desk.rect(10), (620, 30, 600, 900));
            assert_eq!(desk.rect(42), other);
            desk.apply(FocusPrevious);
            desk.apply(Restore);
            assert_eq!(desk.rect(10), moved);
            let original_area = desk.area;
            desk.area = (140, 250, 500, 360);
            assert_eq!(desk.rect(10), desk.area);
            desk.area = original_area;
            assert_eq!(desk.rect(10), moved);
        }
    }

    #[test]
    fn tiled_resize_uses_the_first_visible_tile_as_master_on_both_axes() {
        let mut desk = Desktop::new(CompWindowMode::Tiling, &[10, 42, 99]);
        desk.apply(ToggleFloat);
        desk.apply(FocusNext);
        desk.apply(GrowFocused);
        assert_eq!(desk.rect(42).2, 647);
        desk.apply(ShrinkFocused);
        desk.apply(FocusNext);
        desk.apply(GrowFocused);
        assert_eq!(desk.rect(99).2, 647);
        desk.apply(ShrinkFocused);
        assert_eq!(desk.rect(99).2, 588);
        desk.apply(FlipAxis);
        desk.apply(ExpandWindow);
        assert_eq!(desk.rect(99).3, 482);
        desk.apply(ContractWindow);
        assert_eq!(desk.rect(99).3, 438);
        for _ in 0..10 {
            desk.apply(GrowFocused);
        }
        assert_eq!(desk.rect(99).3, 701);
        for _ in 0..20 {
            desk.apply(ShrinkFocused);
        }
        assert_eq!(desk.rect(99).3, 175);
        desk.apply(BalancePanes);
        assert_eq!(desk.rect(99).3, 438);
        assert!(desk.layout.is_floating(10));
    }

    #[test]
    fn panning_is_persistent_bounded_and_independent_of_focus() {
        let mut desk = Desktop::new(CompWindowMode::NiriStrip, &[10, 42, 99]);
        desk.apply(ScrollViewportRight);
        assert_eq!(desk.focus, 10);
        assert_eq!(desk.rect(10).0, -392);
        desk.apply(BalancePanes);
        assert_eq!(desk.rect(10).0, -392);
        desk.apply(ScrollViewportRight);
        desk.apply(ScrollViewportRight);
        assert_eq!(desk.rect(99), (620, 38, 592, 884));
        desk.apply(ScrollViewportLeft);
        assert_eq!(desk.rect(10).0, -160);
        desk.apply(ScrollViewportLeft);
        assert_eq!(desk.rect(10).0, 28);
        assert_eq!(desk.focus, 10);
        desk.apply(ScrollViewportRight);
        desk.layout.reveal_focus();
        assert_eq!(desk.rect(10).0, 28);
        desk.apply(ScrollViewportRight);
        desk.area = (0, 0, 1000, 600);
        assert_eq!(desk.rect(10).0, 8);
        desk.apply(FocusLast);
        assert_eq!(desk.rect(99).0, 500);
        desk.apply(FocusFirst);
        assert_eq!(desk.rect(10).0, 8);
    }

    #[test]
    fn column_focus_follows_reordered_columns_and_skips_grouped_and_floating_windows() {
        let mut desk = Desktop::new(CompWindowMode::NiriStrip, &[10, 42, 99, 101]);
        desk.apply(MoveColumnRight);
        desk.apply(FocusColumnRight);
        assert_eq!(desk.focus, 99);
        desk.apply(FocusColumnLeft);
        assert_eq!(desk.focus, 10);
        desk.apply(ConsumeWindowIntoColumn);
        assert_eq!(desk.rect(99).0, desk.rect(10).0);
        desk.apply(FocusColumnRight);
        assert_eq!(desk.focus, 101);
        desk.apply(FocusColumnLeft);
        assert_eq!(desk.focus, 10);
        desk.apply(SnapTopRight);
        desk.apply(FocusLast);
        desk.apply(FocusColumnLeft);
        assert_eq!(desk.focus, 99);
        desk.apply(FocusColumnLeft);
        assert_eq!(desk.focus, 42);
    }

    #[test]
    fn fullscreen_temporarily_vacates_a_slot_but_destroying_a_float_releases_it() {
        let mut desk = Desktop::new(CompWindowMode::NiriStrip, &[10, 42, 99]);
        desk.apply(ConsumeWindowIntoColumn);
        desk.apply(CycleColumnWidth);
        let stacked = desk.rect(42);
        let visible = desk.layout.rectangles(desk.area, &[42, 99], 42);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0], (42, (28, 38, stacked.2, 884)));
        desk.apply(FocusNext);
        assert_eq!(desk.rect(42), stacked);
        desk.apply(SnapRightHalf);
        desk.windows.retain(|(id, _)| *id != 42);
        desk.focus = 10;
        assert_eq!(desk.rect(10), (28, 38, stacked.2, 884));
        assert!(!desk.layout.is_floating(42));
        desk.apply(FocusColumnRight);
        assert_eq!(desk.focus, 99);
    }

    #[test]
    fn directional_moves_swap_spatial_neighbors_without_transferring_focus() {
        let mut desk = Desktop::new(CompWindowMode::Tiling, &[10, 42, 99]);
        let master = desk.rect(10);
        let upper = desk.rect(42);
        let lower = desk.rect(99);
        for (action, expected) in [
            (MoveRight, upper),
            (MoveDown, lower),
            (MoveUp, upper),
            (MoveLeft, master),
        ] {
            desk.apply(action);
            assert_eq!(desk.focus, 10);
            assert_eq!(desk.rect(10), expected);
        }
        desk.apply(FocusNext);
        assert_eq!(desk.focus, 42);
        assert_eq!(desk.rect(10), master);
    }

    #[test]
    fn strip_window_moves_preserve_the_rest_of_the_column_and_restore_its_slot() {
        let mut desk = Desktop::new(CompWindowMode::NiriStrip, &[10, 42, 99]);
        desk.apply(ConsumeWindowIntoColumn);
        let lower = desk.rect(42);
        desk.apply(MoveDown);
        assert_eq!(desk.rect(10), lower);
        desk.apply(MoveRight);
        assert_eq!(desk.focus, 10);
        assert!(desk.rect(10).0 > desk.rect(42).0);
        assert_eq!(desk.rect(99).0, desk.rect(42).0);
        desk.apply(FocusPrevious);
        let previous = desk.rect(99);
        desk.apply(Maximize);
        desk.apply(Restore);
        assert_eq!(desk.rect(99), previous);
    }

    #[test]
    fn fullscreen_restarts_half_snaps_without_losing_the_original_rectangle() {
        let mut desk = Desktop::new(CompWindowMode::Floating, &[10, 42]);
        let before = desk.rect(10);
        desk.apply(SnapLeftHalf);
        let half = desk.rect(10);
        for (action, active, enabled) in [
            (ToggleFullscreen, &[10, 42][..], true),
            (SnapLeftHalf, &[42][..], false),
        ] {
            assert_eq!(
                desk.layout.apply(
                    action,
                    desk.area,
                    &mut desk.windows,
                    active,
                    &mut desk.focus,
                    Some(half),
                ),
                WindowEffect::Fullscreen(enabled)
            );
            assert_eq!(desk.rect(10), half);
        }
        desk.apply(Restore);
        assert_eq!(desk.rect(10), before);
    }

    #[test]
    fn background_client_fullscreen_preserves_geometry_and_leaves_the_focused_snap_alone() {
        let mut desk = Desktop::new(CompWindowMode::Floating, &[10, 42]);
        desk.apply(SnapRightHalf);
        desk.apply(FocusNext);
        desk.apply(NudgeRight);
        let original = desk.rect(42);
        desk.apply(SnapLeftHalf);
        desk.apply(FocusPrevious);

        // The workarea grew since the snap, then shrank while the client was fullscreen.
        let clients = [(10, "focused"), (42, "requester")];
        for area in [(20, 30, 1500, 1000), (0, 0, 600, 400)] {
            desk.layout
                .interrupt_client_snap(&clients, area, |&client| client == "requester");
        }
        desk.area = (0, 0, 1800, 1200);
        assert_eq!(desk.rect(42), (20, 30, 750, 1000));
        desk.apply(SnapRightHalf);
        assert_eq!(desk.rect(10), (1200, 0, 600, 1200));
        desk.apply(FocusNext);
        desk.apply(SnapLeftHalf);
        assert_eq!(desk.rect(42), (0, 0, 900, 1200));
        desk.apply(Restore);
        assert_eq!(desk.rect(42), original);
    }

    #[test]
    fn restoring_fullscreen_does_not_consume_the_underlying_snap_restore_point() {
        let mut desk = Desktop::new(CompWindowMode::Floating, &[10, 42]);
        let before = desk.rect(10);
        desk.apply(SnapLeftHalf);
        let snapped = desk.rect(10);
        assert_eq!(
            desk.layout.apply(
                Restore,
                desk.area,
                &mut desk.windows,
                &[42],
                &mut desk.focus,
                Some(snapped)
            ),
            WindowEffect::Fullscreen(false)
        );
        assert_eq!(desk.rect(10), snapped);
        desk.apply(Restore);
        assert_eq!(desk.rect(10), before);
    }

    #[test]
    fn focus_cycles_only_mapped_windows_without_losing_unmapped_geometry() {
        let mut desk = Desktop::new(CompWindowMode::Tiling, &[5, 10, 42, 99, 120]);
        desk.focus = 42;
        desk.apply(SnapLeftHalf);
        desk.focus = 10;
        for (action, expected) in [
            (FocusNext, 99),
            (FocusPrevious, 10),
            (FocusPrevious, 99),
            (FocusFirst, 10),
            (FocusLast, 99),
        ] {
            desk.layout.apply(
                action,
                desk.area,
                &mut desk.windows,
                &[10, 99],
                &mut desk.focus,
                None,
            );
            assert_eq!(desk.focus, expected);
        }
        desk.apply(SnapRightHalf);
        assert_eq!(desk.rect(99), (620, 30, 600, 900));
        assert_eq!(desk.rect(42), (20, 30, 600, 900));
    }

    #[test]
    fn crowded_rooms_keep_one_pixel_cells_inside_the_workarea() {
        for room in [Room::Focus, Room::Stack, Room::Columns, Room::Grid] {
            for (w, h) in [(1000, 10), (1, 3), (7, 1)] {
                for (x, y, width, height) in room.rectangles((23, 47, w, h), 22) {
                    assert!(width > 0 && height > 0);
                    assert!(x >= 23 && x + width <= 23 + w);
                    assert!(y >= 47 && y + height <= 47 + h);
                }
            }
        }
    }

    #[test]
    fn room_cycle_is_independent_of_window_mode_and_fits_the_workarea() {
        let mut desk = Desktop::new(CompWindowMode::Tiling, &[10, 42, 99]);
        let original = desk.rect(10);
        desk.apply(CycleRoomLayout);
        assert_eq!(desk.rect(10), (20, 30, 720, 900));
        assert_eq!(desk.rect(99), (740, 480, 480, 450));
        desk.apply(CycleRoomLayout);
        assert_eq!(desk.rect(99), (740, 62, 480, 868));
        desk.apply(CycleRoomLayout);
        assert_eq!(desk.rect(99), (820, 30, 400, 900));
        desk.apply(CycleRoomLayout);
        assert_eq!(desk.rect(99), (20, 480, 600, 450));
        desk.apply(CycleRoomLayout);
        assert_eq!(desk.rect(99), (740, 480, 480, 450));
        assert_eq!(desk.layout.mode, CompWindowMode::Tiling);
        desk.apply(EnterRoomColumns);
        desk.layout.set_mode(CompWindowMode::Tiling);
        assert_eq!(desk.rect(10), original);
        desk.apply(CycleRoomLayout);
        assert_eq!(desk.rect(99), (20, 480, 600, 450));
    }

    #[test]
    fn equal_room_columns_include_manual_floats_and_distribute_rounding_past_four_windows() {
        let mut desk = Desktop::new(CompWindowMode::NiriStrip, &[10, 42, 99, 102, 124]);
        desk.area = (11, 42, 1003, 600);
        desk.apply(SnapTopHalf);
        desk.apply(EnterRoomColumns);
        let mut edge = 11;
        for id in desk.ids() {
            let (x, y, w, h) = desk.rect(id);
            assert_eq!((x, y, h), (edge, 42, 600));
            assert!((200..=201).contains(&w));
            edge += w;
        }
        assert_eq!(edge, 1014);
        desk.apply(EnterRoomGrid);
        desk.apply(CycleRoomLayout);
        assert_eq!(desk.rect(124), (345, 342, 335, 300));
    }
}
