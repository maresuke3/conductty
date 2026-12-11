//! 端末領域のマウス操作（セルのヒットテスト・ドラッグ選択・クリック貫通防止）の判定。
//! winit の `Window` や `App` を持たずに呼べるよう、状態と判定だけをここに置く

use egui::Pos2;
use term_core::layout::{PaneId, Rect};

/// 選択範囲: (ペイン, 始点 (col, row), 終点 (col, row))
pub type PaneSelection = (PaneId, (usize, usize), (usize, usize));

pub fn rect_contains_pos(rect: Rect, pos: Pos2) -> bool {
    pos.x >= rect.x
        && pos.x <= rect.x + rect.width
        && pos.y >= rect.y
        && pos.y <= rect.y + rect.height
}

/// egui の `consumed` は全画面 CentralPanel のせいで常に true になるため判定に使わない
pub fn should_block_terminal_mouse(
    in_floating_browser: bool,
    modal_open: bool,
    selecting: bool,
) -> bool {
    !selecting && (in_floating_browser || modal_open)
}

/// `pos` を含む最初のペイン矩形のセル `(pane, col, row)`。パディングを除いた左上を原点にする
pub fn cell_in_rects(
    rects: impl IntoIterator<Item = (PaneId, Rect)>,
    pos: Pos2,
    (char_w, row_h): (f32, f32),
    (pad_x, pad_y): (f32, f32),
) -> Option<(PaneId, usize, usize)> {
    let (pane_id, rect) = rects
        .into_iter()
        .find(|(_, rect)| rect_contains_pos(*rect, pos))?;
    let col = ((pos.x - rect.x - pad_x).max(0.0) / char_w).floor() as usize;
    let row = ((pos.y - rect.y - pad_y).max(0.0) / row_h).floor() as usize;
    Some((pane_id, col, row))
}

/// 左ボタンを離したときの選択の結末
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionRelease {
    /// 選択中ではなかった
    Idle,
    /// ドラッグせずに離した（ただのクリック）ので選択を消した
    Cleared,
    /// ドラッグで範囲が決まった（コピー対象）
    Finished(PaneSelection),
}

/// ドラッグ選択の状態
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MouseSelection {
    pub selection: Option<PaneSelection>,
    pub selecting: bool,
}

impl MouseSelection {
    /// フローティングブラウザ内・モーダル表示中のクリックは端末へ通さない（ドラッグ中の離しは通す）
    pub fn blocks(&self, in_floating_browser: bool, modal_open: bool) -> bool {
        should_block_terminal_mouse(in_floating_browser, modal_open, self.selecting)
    }

    /// 左ボタン押下: 当たったセルから選択を始め、フォーカスを移すペインを返す
    pub fn press(&mut self, hit: Option<(PaneId, usize, usize)>) -> Option<PaneId> {
        let (pane_id, col, row) = hit?;
        self.selection = Some((pane_id, (col, row), (col, row)));
        self.selecting = true;
        Some(pane_id)
    }

    /// ドラッグ中のカーソル移動: 選択を始めたペイン内なら終点を更新して true（再描画が要る）
    pub fn drag(&mut self, hit: Option<(PaneId, usize, usize)>) -> bool {
        match (self.selecting, hit, self.selection) {
            (true, Some((pane_id, col, row)), Some((sel_pane, start, _)))
                if pane_id == sel_pane =>
            {
                self.selection = Some((sel_pane, start, (col, row)));
                true
            }
            _ => false,
        }
    }

    pub fn release(&mut self) -> SelectionRelease {
        if !self.selecting {
            return SelectionRelease::Idle;
        }
        self.selecting = false;
        match self.selection {
            Some((_, start, end)) if start == end => {
                self.selection = None;
                SelectionRelease::Cleared
            }
            Some(sel) => SelectionRelease::Finished(sel),
            None => SelectionRelease::Idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use term_core::grid::TerminalGrid;
    use term_core::layout::{SplitDirection, WorkspaceManager};

    const CELL: (f32, f32) = (10.0, 20.0);
    const PAD: (f32, f32) = (4.0, 2.0);
    const PANE_A: PaneId = 1;
    const PANE_B: PaneId = 2;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn cell_in_rects_maps_pixels_to_cells_minus_padding() {
        let rects = [
            (PANE_A, rect(0.0, 0.0, 100.0, 100.0)),
            (PANE_B, rect(100.0, 0.0, 100.0, 100.0)),
        ];
        assert_eq!(
            cell_in_rects(rects, Pos2::new(4.0 + 25.0, 2.0 + 45.0), CELL, PAD),
            Some((PANE_A, 2, 2))
        );
        assert_eq!(
            cell_in_rects(rects, Pos2::new(150.0, 1.0), CELL, PAD),
            Some((PANE_B, 4, 0))
        );
        assert_eq!(
            cell_in_rects(rects, Pos2::new(250.0, 10.0), CELL, PAD),
            None
        );
    }

    #[test]
    fn selection_press_drag_release_lifecycle() {
        let mut m = MouseSelection::default();
        assert_eq!(m.release(), SelectionRelease::Idle);
        assert_eq!(m.press(None), None);
        assert!(!m.selecting);

        assert_eq!(m.press(Some((PANE_A, 1, 0))), Some(PANE_A));
        assert!(!m.blocks(true, true), "ドラッグ中の離しは端末へ通す");
        // 別ペインへはみ出した移動は終点を動かさない
        assert!(!m.drag(Some((PANE_B, 3, 0))));
        assert!(m.drag(Some((PANE_A, 4, 1))));
        assert_eq!(
            m.release(),
            SelectionRelease::Finished((PANE_A, (1, 0), (4, 1)))
        );
        assert!(!m.selecting);
        assert!(m.selection.is_some(), "確定した選択は表示のため残す");

        // ドラッグなしのクリックは選択を消す
        m.press(Some((PANE_B, 2, 2)));
        assert_eq!(m.release(), SelectionRelease::Cleared);
        assert_eq!(m.selection, None);
    }

    /// 実 egui コンテキストで本番と同じ全画面 `CentralPanel`（＋任意でパレット Window）を描き、
    /// そのフレームに入れたポインタ入力を、本番と同じ判定（貫通防止 → ヒットテスト → 選択・フォーカス）に通す
    struct GuiHarness {
        ctx: egui::Context,
        manager: WorkspaceManager,
        mouse: MouseSelection,
        terminal_area: Rect,
        palette_open: bool,
        /// フローティングブラウザの枠（表示中のみ）
        floating_browser: Option<Rect>,
        grid_b: TerminalGrid,
        last_pos: Pos2,
        /// 直近のボタン入力で egui_winit が返す `consumed`（その時点の `egui_wants_pointer_input()`）
        last_egui_consumed: bool,
    }

    impl GuiHarness {
        fn new() -> Self {
            let mut manager = WorkspaceManager::new(PANE_A);
            assert!(
                manager
                    .active_tab_mut()
                    .split_focused(PANE_B, SplitDirection::Vertical)
            );
            manager.active_tab_mut().focused_pane = PANE_A;
            let mut grid_b = TerminalGrid::new(40, 10);
            grid_b.feed_bytes(b"hello world\r\nsecond line");
            let mut h = Self {
                ctx: egui::Context::default(),
                manager,
                mouse: MouseSelection::default(),
                terminal_area: rect(0.0, 0.0, 0.0, 0.0),
                palette_open: false,
                floating_browser: None,
                grid_b,
                last_pos: Pos2::ZERO,
                last_egui_consumed: false,
            };
            h.frame(Vec::new());
            assert!(
                h.terminal_area.width > 0.0,
                "CentralPanel から端末領域を得る"
            );
            h
        }

        /// 1 フレーム回し、CentralPanel の矩形を端末領域として取る（本番の computed_terminal_area と同じ）
        fn frame(&mut self, events: Vec<egui::Event>) {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let palette_open = self.palette_open;
            let mut area = None;
            let mut output = self.ctx.run_ui(input, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        let r = ui.max_rect();
                        area = Some(rect(r.min.x, r.min.y, r.width(), r.height()));
                    });
                if palette_open {
                    egui::Window::new("command_palette_modal")
                        .title_bar(false)
                        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 80.0))
                        .fixed_size(egui::vec2(560.0, 380.0))
                        .show(ui.ctx(), |ui| ui.label("palette"));
                }
            });
            // GPU に渡さないテクスチャ差分は捨てる（未処理のまま drop すると epaint が debug_assert で落ちる）
            output.textures_delta.clear();
            if let Some(area) = area {
                self.terminal_area = area;
            }
        }

        fn rects(&self) -> Vec<(PaneId, Rect)> {
            self.manager.active_tab().visible_rects(self.terminal_area)
        }

        /// App::hit_test_cell と同じ: フローティングブラウザの枠内は端末のセルに当たらない
        fn hit(&self, pos: Pos2) -> Option<(PaneId, usize, usize)> {
            if self
                .floating_browser
                .is_some_and(|f| rect_contains_pos(f, pos))
            {
                return None;
            }
            cell_in_rects(self.rects(), pos, CELL, PAD)
        }

        fn cell_center(&self, pane: PaneId, col: usize, row: usize) -> Pos2 {
            let (_, r) = self
                .rects()
                .into_iter()
                .find(|(id, _)| *id == pane)
                .expect("pane rect");
            Pos2::new(
                r.x + PAD.0 + (col as f32 + 0.5) * CELL.0,
                r.y + PAD.1 + (row as f32 + 0.5) * CELL.1,
            )
        }

        fn button(&mut self, pos: Pos2, pressed: bool) -> bool {
            // winit の CursorMoved → MouseInput と同じ順: ホバーのフレームを回してから、
            // egui_winit が MouseInput に返す consumed（= egui_wants_pointer_input()）を取る
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.last_egui_consumed = self.ctx.egui_wants_pointer_input();
            self.frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
            self.last_pos = pos;
            // App::window_event の MouseInput と同じ順で判定する
            let in_floating_browser = self
                .floating_browser
                .is_some_and(|f| rect_contains_pos(f, pos));
            if self.mouse.blocks(in_floating_browser, self.palette_open) {
                return false;
            }
            if pressed && let Some(pane) = self.mouse.press(self.hit(pos)) {
                self.manager.active_tab_mut().focused_pane = pane;
            }
            true
        }

        fn press(&mut self, pos: Pos2) -> bool {
            self.button(pos, true)
        }

        fn release(&mut self, pos: Pos2) -> Option<SelectionRelease> {
            self.button(pos, false).then(|| self.mouse.release())
        }

        fn move_to(&mut self, pos: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.last_pos = pos;
            self.mouse.drag(self.hit(pos));
        }

        fn focused(&self) -> PaneId {
            self.manager.active_tab().focused_pane
        }
    }

    #[test]
    fn egui_central_panel_click_moves_focus_to_other_pane() {
        let mut h = GuiHarness::new();
        let target = h.cell_center(PANE_B, 3, 1);
        assert!(h.press(target));
        // 全画面 CentralPanel の上なので egui は pointer を欲しがる（= egui_winit の consumed が true）
        assert!(
            h.last_egui_consumed,
            "前提: egui が consumed を返す状況でもクリックを通すことを検証する"
        );
        assert_eq!(
            h.focused(),
            PANE_B,
            "ペイン A → B へクリックでフォーカス移動"
        );
        assert_eq!(h.release(target), Some(SelectionRelease::Cleared));
        assert_eq!(h.mouse.selection, None);

        // B → A へも戻れる
        let back = h.cell_center(PANE_A, 0, 0);
        h.press(back);
        h.release(back);
        assert_eq!(h.focused(), PANE_A);
    }

    #[test]
    fn egui_drag_selection_extracts_text_from_grid() {
        let mut h = GuiHarness::new();
        let start = h.cell_center(PANE_B, 0, 0);
        assert!(h.press(start));
        h.move_to(h.cell_center(PANE_B, 2, 0));
        h.move_to(h.cell_center(PANE_B, 4, 0));
        let end = h.last_pos;
        let Some(SelectionRelease::Finished((pane, a, b))) = h.release(end) else {
            panic!("drag should finish a selection: {:?}", h.mouse);
        };
        assert_eq!((pane, a, b), (PANE_B, (0, 0), (4, 0)));
        assert_eq!(h.grid_b.extract_text(a, b), "hello");
        assert_eq!(h.focused(), PANE_B);

        // 行をまたぐドラッグ
        h.press(h.cell_center(PANE_B, 6, 0));
        h.move_to(h.cell_center(PANE_B, 5, 1));
        let Some(SelectionRelease::Finished((_, a, b))) = h.release(h.last_pos) else {
            panic!("multi-line drag should finish a selection");
        };
        assert_eq!(h.grid_b.extract_text(a, b), "world\nsecond");
    }

    #[test]
    fn egui_drag_selection_joins_soft_wrapped_line() {
        let mut h = GuiHarness::new();
        // 40 列のペインで 3 行目から 2 行に折り返す長いコマンド
        let cmd = "curl -fsSL https://example.com/install.sh?version=1.2.3 | sh";
        h.grid_b.feed_bytes(format!("\r\n{cmd}").as_bytes());
        h.press(h.cell_center(PANE_B, 0, 2));
        h.move_to(h.cell_center(PANE_B, 10, 3));
        h.move_to(h.cell_center(PANE_B, 39, 3));
        let Some(SelectionRelease::Finished((_, a, b))) = h.release(h.last_pos) else {
            panic!("drag over wrapped line should finish a selection");
        };
        assert_eq!(h.grid_b.extract_text(a, b), cmd);
    }

    #[test]
    fn egui_click_inside_floating_browser_is_blocked() {
        let mut h = GuiHarness::new();
        let target = h.cell_center(PANE_B, 3, 1);
        h.floating_browser = Some(rect(target.x - 50.0, target.y - 50.0, 200.0, 200.0));

        assert!(!h.press(target), "ブラウザ枠内のクリックは端末へ通さない");
        assert!(h.release(target).is_none());
        assert_eq!(h.focused(), PANE_A);
        assert_eq!(h.mouse, MouseSelection::default());

        // 枠の外（同じペイン B の別の場所）は通す
        let outside = h.cell_center(PANE_B, 30, 9);
        assert!(h.press(outside));
        assert_eq!(h.focused(), PANE_B);
    }

    #[test]
    fn egui_click_while_modal_open_is_blocked() {
        let mut h = GuiHarness::new();
        h.palette_open = true;
        let target = h.cell_center(PANE_B, 3, 8);
        assert!(!h.press(target), "パレット表示中のクリックは端末へ通さない");
        h.move_to(h.cell_center(PANE_B, 8, 8));
        assert!(h.release(h.last_pos).is_none());
        assert_eq!(h.focused(), PANE_A);
        assert_eq!(h.mouse, MouseSelection::default());

        // モーダルを閉じれば通る
        h.palette_open = false;
        assert!(h.press(target));
        assert_eq!(h.focused(), PANE_B);
    }

    #[test]
    fn drag_started_before_modal_can_still_release() {
        let mut h = GuiHarness::new();
        h.press(h.cell_center(PANE_B, 0, 0));
        h.move_to(h.cell_center(PANE_B, 4, 0));
        h.palette_open = true;
        assert!(matches!(
            h.release(h.last_pos),
            Some(SelectionRelease::Finished(_))
        ));
        assert!(!h.mouse.selecting);
    }
}
